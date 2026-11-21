use super::{Task, TaskContext};
use crate::block::{BlockAbsorb, BlockDelta};
use crate::error::Result;
use crate::tree::event::Event;
use async_stream::try_stream;
use futures::{Stream, StreamExt, stream};
use serde_json::Value;
use std::mem;
use std::pin::Pin;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};
use wind_ai::{Chat, Chunk, Content, Message, Model, ProviderError, Role, Tools};

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

enum LlmEvent {
    Block(Vec<BlockDelta>),
    Finish(Message),
}

/// 工具结果进 tool 消息, 其余进 user 消息
pub(crate) fn messages_of(input: Vec<Content>) -> Vec<Message> {
    let mut results = Vec::new();
    let mut rest = Vec::new();
    for content in input {
        match content {
            Content::ToolCallRes { .. } => results.push(content),
            content => rest.push(content),
        }
    }
    let mut messages = Vec::new();
    if !results.is_empty() {
        messages.push(Message::new(Role::Tool, results));
    }
    if !rest.is_empty() {
        messages.push(Message::new(Role::User, rest));
    }
    messages
}

pub struct LlmTask {
    pub adapter: Chat,
    pub model: Model,
    pub body: Value,
}
impl LlmTask {
    pub fn new(
        adapter: Chat,
        contexts: &mut Vec<Message>,
        input: Vec<Message>,
        model: Model,
        tools: Vec<Tools>,
    ) -> Result<Self> {
        contexts.extend(input);
        let body = adapter.body(
            &model,
            contexts,
            (!tools.is_empty()).then_some(tools.as_slice()),
        )?;

        Ok(Self {
            adapter,
            model,
            body,
        })
    }

    fn run_inner(self, ctx: TaskContext) -> impl Stream<Item = Result<LlmEvent>> + Send {
        let Self { adapter, model, .. } = self;
        let streaming = model
            .config
            .as_ref()
            .and_then(|config| config.get("stream"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut absorber = BlockAbsorb::new(Role::Assistant);
        let mut pending = Vec::new();
        let mut flush = interval(FLUSH_INTERVAL);
        flush.set_missed_tick_behavior(MissedTickBehavior::Delay);

        try_stream! {
            let mut chunks: Pin<
                Box<dyn Stream<Item = std::result::Result<Chunk, ProviderError>> + Send + '_>,
            > = if streaming {
                let chunks = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    chunks = adapter.once_stream(&model, self.body) => chunks,
                };
                Box::pin(chunks?)
            } else {
                let message = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    message = adapter.once(&model, self.body) => message,
                };
                Box::pin(stream::iter([Ok(Chunk::Full(message?)), Ok(Chunk::Done)]))
            };
            loop {
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => break,
                    chunk = chunks.next() => match chunk {
                        Some(Ok(Chunk::Delta(delta))) => {
                            pending.extend(absorber.absorb_delta(delta));
                        }
                        Some(Ok(Chunk::Full(message))) => {
                            if !pending.is_empty() {
                                yield LlmEvent::Block(mem::take(&mut pending));
                            }
                            yield LlmEvent::Finish(message);
                            return
                        },
                        Some(Ok(Chunk::Done)) | None => break,
                        Some(Err(error)) => {
                            if !pending.is_empty() {
                                yield LlmEvent::Block(mem::take(&mut pending));
                            }
                            let mut message = absorber.finish();
                            message.push_content(Content::new_text(error.to_string()));
                            yield LlmEvent::Finish(message.into());
                            return
                        }
                    },
                    _ = flush.tick(), if !pending.is_empty() => {
                        yield LlmEvent::Block(mem::take(&mut pending));
                    }
                }
            }
            if !pending.is_empty() {
                yield LlmEvent::Block(mem::take(&mut pending));
            }
            yield LlmEvent::Finish(absorber.finish().into());
        }
    }
}

#[async_trait::async_trait]
impl Task for LlmTask {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let cancel = ctx.cancel.clone();

        let mut events = Box::pin(self.run_inner(ctx));
        let mut result = None;
        let mut error = None;
        while let Some(event) = events.next().await {
            match event {
                Ok(LlmEvent::Finish(message)) => {
                    result = Some(message);
                    break;
                }
                Ok(LlmEvent::Block(delta)) => {
                    let _ = event_tx.send(Event::Partial { node, job, delta }).await;
                }
                Err(err) => {
                    log::error!("[jobs] llm run failed on node {node} job {job}: {err}");
                    error = Some(err.to_string());
                    break;
                }
            }
        }

        if let Some(error) = error {
            let _ = event_tx
                .send(Event::Failed {
                    node,
                    job: Some(job),
                    error,
                })
                .await;
            return;
        };
        if let Some(result) = result {
            let event = if cancel.is_cancelled() {
                Event::Aborted { node, job, result }
            } else {
                Event::Completed { node, job, result }
            };
            let _ = event_tx.send(event).await;
        };
    }
}
