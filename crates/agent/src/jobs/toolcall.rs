use super::{Job, TaskContext};
use crate::context::Contexts;
use crate::error::{CoreError, Result};
use crate::handler::Command;
use crate::tools::{CallCtx, ToolChunk, ToolDelta, ToolHost, ToolId, ToolRequest};
use crate::tree::event::Event;
use ai::{Content, Message, Role};
use futures::StreamExt;
use serde_json::Value;
use std::mem;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout_at};

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);
const BATCH_BYTES: usize = 64 * 1024;
const BATCH_ITEMS: usize = 128;

pub struct ToolCallJob {
    call_id: String,
    tool: ToolId,
    arguments: Value,
    host: Arc<dyn ToolHost>,
    contexts: Option<Arc<Contexts>>,
}

impl ToolCallJob {
    pub fn new(
        call_id: String,
        tool: ToolId,
        arguments: Value,
        host: Arc<dyn ToolHost>,
        contexts: Option<Arc<Contexts>>,
    ) -> Self {
        Self {
            call_id,
            tool,
            arguments,
            host,
            contexts,
        }
    }

    async fn call(self, task: &TaskContext, event_tx: &mpsc::Sender<Command>) -> Result<Value> {
        let id = &self.tool;
        let tool = self
            .host
            .list_tools()
            .into_iter()
            .find(|tool| tool.matches(&id.source, &id.server_name, &id.tool_name))
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {}", id.full_name())))?;
        if let Some(schema) = tool.input {
            let validator = jsonschema::validator_for(schema.as_value()).map_err(|error| {
                CoreError::Denied(format!(
                    "invalid tool schema for {}: {error}",
                    id.full_name()
                ))
            })?;
            validator
                .validate(&self.arguments)
                .map_err(|error| CoreError::Denied(format!("invalid tool params: {error}")))?;
        }
        let request = ToolRequest {
            source: self.tool.source,
            server_name: self.tool.server_name,
            tool_name: self.tool.tool_name,
            arguments: self.arguments,
        };
        let deadline = Instant::now()
            .checked_add(self.host.timeout(&request))
            .ok_or_else(|| CoreError::Denied("invalid tool timeout".into()))?;
        let ctx = CallCtx {
            contexts: self.contexts,
            node: task.node,
            call_id: self.call_id.clone(),
            cancel: task.cancel.clone(),
            deadline,
        };
        let mut stream = self.host.call(request, ctx);
        let mut batch = Batch {
            task,
            tx: event_tx,
            call_id: &self.call_id,
            pending: Vec::new(),
            bytes: 0,
            flush_at: Instant::now() + FLUSH_INTERVAL,
        };
        let consume = async {
            loop {
                tokio::select! {
                    biased;
                    _ = sleep_until(batch.flush_at), if !batch.pending.is_empty() => batch.flush().await?,
                    chunk = stream.next() => match chunk {
                        Some(Ok(ToolChunk::Delta(delta))) => batch.push(delta).await?,
                        Some(Ok(ToolChunk::Finish(value))) => return Ok(value),
                        Some(Err(error)) => return Err(error.into()),
                        None => return Err(CoreError::Internal("tool stream ended without a result".into())),
                    }
                }
            }
        };
        let result = timeout_at(deadline, consume).await;
        drop(stream);
        batch.flush().await?;
        result.unwrap_or_else(|_| {
            Err(CoreError::Denied(format!(
                "tool call {} timed out",
                self.call_id
            )))
        })
    }
}

struct Batch<'a> {
    task: &'a TaskContext,
    tx: &'a mpsc::Sender<Command>,
    call_id: &'a str,
    pending: Vec<ToolDelta>,
    bytes: usize,
    flush_at: Instant,
}

impl Batch<'_> {
    async fn push(&mut self, delta: ToolDelta) -> Result<()> {
        match delta {
            ToolDelta::Text { text } => self.text(text, |text| ToolDelta::Text { text }).await,
            ToolDelta::Stdout { text } => self.text(text, |text| ToolDelta::Stdout { text }).await,
            ToolDelta::Stderr { text } => self.text(text, |text| ToolDelta::Stderr { text }).await,
            ToolDelta::Progress(mut progress) => {
                let mut bytes = 0;
                if let Some(message) = &mut progress.message {
                    message.truncate(message.floor_char_boundary(BATCH_BYTES));
                    bytes = message.len();
                }
                self.append(ToolDelta::Progress(progress), bytes).await
            }
        }
    }

    async fn text(&mut self, text: String, wrap: fn(String) -> ToolDelta) -> Result<()> {
        if text.len() <= BATCH_BYTES {
            let len = text.len();
            return self.append(wrap(text), len).await;
        }
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let (part, tail) = rest.split_at(rest.floor_char_boundary(BATCH_BYTES));
            self.append(wrap(part.to_owned()), part.len()).await?;
            rest = tail;
        }
        Ok(())
    }

    async fn append(&mut self, delta: ToolDelta, bytes: usize) -> Result<()> {
        if self.bytes + bytes > BATCH_BYTES {
            self.flush().await?;
        }
        self.pending.push(delta);
        self.bytes += bytes;
        if self.bytes == BATCH_BYTES || self.pending.len() == BATCH_ITEMS {
            self.flush().await?;
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let event = Event::ToolDelta {
            node: self.task.node,
            job: self.task.job,
            call_id: self.call_id.to_owned(),
            delta: mem::take(&mut self.pending),
        };
        self.tx
            .send(Command::Event(event))
            .await
            .map_err(|_| CoreError::Closed)?;
        self.bytes = 0;
        self.flush_at = Instant::now() + FLUSH_INTERVAL;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Job for ToolCallJob {
    async fn run(self: Box<Self>, task: TaskContext, event_tx: mpsc::Sender<Command>) {
        let node = task.node;
        let job = task.job;
        let call_id = self.call_id.clone();
        let result = self.call(&task, &event_tx).await;
        let event = match result {
            Ok(content) => Event::Completed {
                node,
                job,
                result: Message::new(Role::Tool, vec![Content::new_tool_result(call_id, content)]),
                plan: None,
            },
            Err(error) => {
                log::error!("[job] tool call failed on node {node} job {job}: {error}");
                Event::Failed {
                    node,
                    job: Some(job),
                    error: error.to_string(),
                }
            }
        };
        let _ = event_tx.send(Command::Event(event)).await;
    }
}
