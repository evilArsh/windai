use super::{Job, TaskContext};
use crate::block::{BlockAbsorb, BlockDelta};
use crate::context::{Context, Contexts};
use crate::error::Result;
use crate::jobs::Lines;
use crate::router::{RegisteredModel, Router};
use crate::rule::apply_rules_to_body;
use crate::tree::event::Event;
use ai::{Chunk, Message, ProviderError, Role, adapter_of, once, once_stream};
use async_stream::try_stream;
use futures::stream::{BoxStream, Stream, StreamExt, iter};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use std::{mem, slice};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

enum ModelEvent {
    Block(Vec<BlockDelta>),
    Finish(Message),
}

pub struct ModelJob {
    registered: Arc<RegisteredModel>,
    contexts: Arc<Contexts>,
    task_pending: Vec<Context>,
    router: Arc<Router>,
}

impl ModelJob {
    pub fn new(
        contexts: Arc<Contexts>,
        task_pending: Vec<Context>,
        registered: Arc<RegisteredModel>,
        router: Arc<Router>,
    ) -> Self {
        Self {
            registered,
            contexts,
            task_pending,
            router,
        }
    }

    fn streaming(&self) -> bool {
        self.registered
            .model()
            .config
            .as_ref()
            .and_then(|config| config.get("stream"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn run_inner(self, ctx: TaskContext) -> impl Stream<Item = Result<ModelEvent>> + Send {
        let streaming = self.streaming();
        let Self {
            registered,
            contexts,
            task_pending,
            router,
        } = self;
        let adapter = adapter_of(registered.model().adapter);
        let messages = contexts.render(&task_pending);
        log::debug!(
            "[ModelJob] adapter={}\n{}\n\n{}\n\n",
            registered.model(),
            adapter.kind(),
            Lines(messages.last().map(slice::from_ref).unwrap_or_default())
        );
        let mut absorber = BlockAbsorb::new(Role::Assistant);
        let mut pending = Vec::new();
        let mut flush = interval(FLUSH_INTERVAL);
        flush.set_missed_tick_behavior(MissedTickBehavior::Delay);

        try_stream! {
            if ctx.cancel.is_cancelled() {
                yield ModelEvent::Finish(absorber.finish().into());
                return
            }
            let tools = router.tools();
            log::debug!("[ModelTask] tools=\n{}", Lines(&tools));
            let model = registered.model();
            let mut body = adapter
                .body(
                    model,
                    &messages,
                    (!tools.is_empty()).then_some(tools.as_slice()),
                )
                .await?;
            if let Some(rules) = registered.rules() {
                apply_rules_to_body(rules, registered.context(), &mut body)?;
            }
            let mut chunks: BoxStream<'_, std::result::Result<Chunk, ProviderError>> = if streaming {
                let chunks = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield ModelEvent::Finish(absorber.finish().into());
                        return
                    },
                    chunks = once_stream(adapter.as_ref(), model, body) => chunks,
                };
                chunks?
            } else {
                let message = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield ModelEvent::Finish(absorber.finish().into());
                        return
                    },
                    message = once(adapter.as_ref(), model, body) => message,
                };
                iter([Ok(Chunk::Full(message?)), Ok(Chunk::Done)]).boxed()
            };
            let outcome = loop {
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => break Ok(()),
                    chunk = chunks.next() => match chunk {
                        Some(Ok(Chunk::Delta(delta))) => {
                            pending.extend(absorber.absorb_delta(delta));
                        }
                        Some(Ok(Chunk::Full(message))) => {
                            if !pending.is_empty() {
                                yield ModelEvent::Block(mem::take(&mut pending));
                            }
                            yield ModelEvent::Finish(message);
                            return
                        },
                        Some(Ok(Chunk::Done)) | None => break Ok(()),
                        Some(Err(error)) => break Err(error),
                    },
                    _ = flush.tick(), if !pending.is_empty() => {
                        yield ModelEvent::Block(mem::take(&mut pending));
                    }
                }
            };
            if !pending.is_empty() {
                yield ModelEvent::Block(mem::take(&mut pending));
            }
            outcome?;
            yield ModelEvent::Finish(absorber.finish().into());
        }
    }
}

#[async_trait::async_trait]
impl Job for ModelJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let router = self.router.clone();

        let mut events = Box::pin(self.run_inner(ctx));
        while let Some(event) = events.next().await {
            match event {
                Ok(ModelEvent::Finish(result)) => {
                    let plan = Some(router.plan(&result));
                    let _ = event_tx
                        .send(Event::Completed {
                            node,
                            job,
                            result,
                            plan,
                            input: None,
                        })
                        .await;
                    return;
                }
                Ok(ModelEvent::Block(delta)) => {
                    let _ = event_tx.send(Event::Partial { node, job, delta }).await;
                }
                Err(err) => {
                    log::error!("[job] model run failed on node {node} job {job}: {err}");
                    let _ = event_tx
                        .send(Event::Failed {
                            node,
                            job: Some(job),
                            error: err.to_string(),
                        })
                        .await;
                    return;
                }
            }
        }
    }
}
