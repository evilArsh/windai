use super::{Job, TaskContext};
use crate::error::{CoreError, Result};
use crate::handler::Command;
use crate::tools::{CallCtx, ToolHost, ToolId};
use crate::tree::event::Event;
use ai::{Content, Message, Role};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};

const CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub struct ToolCallJob {
    ctx: CallCtx,
    tool: ToolId,
    arguments: Value,
    host: Arc<dyn ToolHost>,
}

impl ToolCallJob {
    pub fn new(
        call_id: String,
        tool: ToolId,
        arguments: Value,
        host: Arc<dyn ToolHost>,
        task: &TaskContext,
    ) -> Self {
        Self {
            ctx: CallCtx {
                node: task.node,
                call_id,
                cancel: task.cancel.clone(),
                deadline: Instant::now() + CALL_TIMEOUT,
            },
            tool,
            arguments,
            host,
        }
    }
    async fn call(self) -> Result<Value> {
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
        self.host
            .call(
                &id.source,
                &id.server_name,
                &id.tool_name,
                self.arguments,
                self.ctx,
            )
            .await
    }
}

#[async_trait::async_trait]
impl Job for ToolCallJob {
    async fn run(self: Box<Self>, task: TaskContext, event_tx: mpsc::Sender<Command>) {
        let node = task.node;
        let job = task.job;
        let call_id = self.ctx.call_id.clone();
        let deadline = self.ctx.deadline;
        let result = timeout_at(deadline, self.call())
            .await
            .unwrap_or_else(|_| Err(CoreError::Denied(format!("tool call {call_id} timed out"))));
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
