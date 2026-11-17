use super::{Task, TaskContext};
use crate::block::{BlockAbsorb, BlockDelta};
use crate::error::Result;
use crate::tree::event::Event;
use async_stream::try_stream;
use futures::{Stream, StreamExt, stream};
use serde_json::Value;
use std::mem;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{MissedTickBehavior, interval};
use wind_ai::chat::{Chunk, ProviderError, once, stream as chat_stream};
use wind_ai::{ChatAdapter, ChatModel, Content, Message, Role, Tools};

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

enum LlmEvent {
    Block(Vec<BlockDelta>),
    Finish(Message),
}

pub struct LlmTask {
    pub contexts: Arc<Vec<Message>>,
    pub adapter: Box<dyn ChatAdapter>,
    pub model: ChatModel,
    pub tools: Option<Vec<Tools>>,
    pub base_url: String,
    pub api_key: String,
}
impl LlmTask {
    pub fn new(
        contexts: Arc<Vec<Message>>,
        adapter: Box<dyn ChatAdapter>,
        model: ChatModel,
        tools: Option<Vec<Tools>>,
        base_url: String,
        api_key: String,
    ) -> Self {
        Self {
            contexts,
            adapter,
            model,
            tools,
            base_url,
            api_key,
        }
    }

    fn run_inner(&self, ctx: TaskContext) -> impl Stream<Item = Result<LlmEvent>> + Send {
        try_stream! {
            let body = self
                .adapter
                .build_request(&self.model, &self.contexts, self.tools.as_deref())?;

            let streaming = self
                .model
                .config
                .as_ref()
                .and_then(|config| config.get("stream"))
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let mut chunks: Pin<
                Box<dyn Stream<Item = std::result::Result<Chunk, ProviderError>> + Send + '_>,
            > = if streaming {
                Box::pin(
                    chat_stream(
                        self.adapter.as_ref(),
                        &self.base_url,
                        self.model.endpoint.as_deref(),
                        &self.api_key,
                        body,
                    )
                    .await?,
                )
            } else {
                let message = once(
                    self.adapter.as_ref(),
                    &self.model,
                    &self.base_url,
                    &self.api_key,
                    body,
                )
                .await?;
                Box::pin(stream::iter([Ok(Chunk::Full(message)), Ok(Chunk::Done)]))
            };

            let mut absorber = BlockAbsorb::new(Role::Assistant);
            let mut pending = Vec::new();
            let mut flush = interval(FLUSH_INTERVAL);
            flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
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
                            yield LlmEvent::Finish(message.into());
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
    async fn run(&self, ctx: TaskContext) {
        let node = ctx.node;
        let job = ctx.job;

        let event_tx = ctx.event_tx.clone();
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
                    event_tx.send(Event::Partial { node, job, delta }).await;
                }
                Err(err) => {
                    log::error!("[jobs] llm run failed on node {node} job {job}: {err}");
                    error = Some(err.to_string());
                    break;
                }
            }
        }

        if let Some(error) = error {
            event_tx.send(Event::Failed { node, job, error }).await;
            return;
        };
        if let Some(result) = result {
            event_tx.send(Event::Completed { node, job, result }).await;
        };
    }
}
