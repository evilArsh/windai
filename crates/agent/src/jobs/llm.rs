use super::{Task, TaskContext};
use crate::block::{BlockAbsorb, BlockDelta};
use crate::error::Result;
use crate::jobs::Lines;
use crate::router::Router;
use crate::rule::{apply_rules, context_of, rules_of};
use crate::tree::event::Event;
use ai::{Chat, Chunk, Message, Model, ProviderError, Role};
use async_stream::try_stream;
use futures::{Stream, StreamExt, stream};
use rule::RuleSet;
use serde_json::Value;
use std::mem;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

enum LlmEvent {
    Block(Vec<BlockDelta>),
    Finish(Message),
}

fn rewrite_body(model: &Model, mut body: Value, rules: Option<&RuleSet>) -> Result<Value> {
    if let Some(rules) = rules {
        apply_rules(rules, &mut body, &context_of(model))?;
    }
    Ok(body)
}

pub struct LlmJob {
    adapter: Chat,
    model: Model,
    contexts: Vec<Message>,
    router: Arc<Router>,
    rules: Option<RuleSet>,
}
impl LlmJob {
    pub fn new(adapter: Chat, contexts: Vec<Message>, model: Model, router: Arc<Router>) -> Self {
        log::debug!(
            "[New LlmTask] model={} adapter={} contexts={}",
            model,
            adapter.as_ref(),
            contexts.len()
        );

        Self {
            adapter,
            rules: rules_of(&model),
            model,
            contexts,
            router,
        }
    }

    fn run_inner(&self, ctx: TaskContext) -> impl Stream<Item = Result<LlmEvent>> + Send {
        let Self {
            adapter,
            model,
            contexts,
            router,
            rules,
        } = self;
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
            if ctx.cancel.is_cancelled() {
                yield LlmEvent::Finish(absorber.finish().into());
                return
            }
            let tools = router.tools();
            log::debug!("[LlmTask] tools=\n{}", Lines(&tools));
            let prepared = adapter.body(
                model,
                contexts,
                (!tools.is_empty()).then_some(tools.as_slice()),
            )?;
            let body = rewrite_body(model, prepared, rules.as_ref())?;
            let mut chunks: Pin<
                Box<dyn Stream<Item = std::result::Result<Chunk, ProviderError>> + Send + '_>,
            > = if streaming {
                let chunks = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    chunks = adapter.once_stream(model, body) => chunks,
                };
                Box::pin(chunks?)
            } else {
                let message = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    message = adapter.once(model, body) => message,
                };
                Box::pin(stream::iter([Ok(Chunk::Full(message?)), Ok(Chunk::Done)]))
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
                                yield LlmEvent::Block(mem::take(&mut pending));
                            }
                            yield LlmEvent::Finish(message);
                            return
                        },
                        Some(Ok(Chunk::Done)) | None => break Ok(()),
                        Some(Err(error)) => break Err(error),
                    },
                    _ = flush.tick(), if !pending.is_empty() => {
                        yield LlmEvent::Block(mem::take(&mut pending));
                    }
                }
            };
            if !pending.is_empty() {
                yield LlmEvent::Block(mem::take(&mut pending));
            }
            outcome?;
            yield LlmEvent::Finish(absorber.finish().into());
        }
    }
}

#[async_trait::async_trait]
impl Task for LlmJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let mut events = Box::pin(self.run_inner(ctx));
        while let Some(event) = events.next().await {
            match event {
                Ok(LlmEvent::Finish(result)) => {
                    let plan = Some(self.router.plan(&result));
                    let _ = event_tx
                        .send(Event::Completed {
                            node,
                            job,
                            result,
                            plan,
                        })
                        .await;
                    return;
                }
                Ok(LlmEvent::Block(delta)) => {
                    let _ = event_tx.send(Event::Partial { node, job, delta }).await;
                }
                Err(err) => {
                    log::error!("[jobs] llm run failed on node {node} job {job}: {err}");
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
