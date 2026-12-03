use super::{Job, TaskContext};
use crate::block::{BlockAbsorb, BlockDelta};
use crate::error::Result;
use crate::jobs::Lines;
use crate::router::{Resource, Router};
use crate::rule::{apply_rules_to_body, rules_of};
use crate::tree::event::Event;
use ai::{Chunk, Content, Message, Model, ProviderError, Role, adapter_of, once, once_stream};
use async_stream::try_stream;
use futures::stream::{BoxStream, Stream, StreamExt, iter};
use rule::RuleSet;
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
    model: Model,
    input: Vec<Message>,
    contexts: Vec<Message>,
    router: Arc<Router>,
    rules: Option<RuleSet>,
}

fn system_message<'a>(resources: impl Iterator<Item = &'a Resource>) -> Option<Message> {
    let text = resources
        .map(|resource| resource.content.to_owned())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then(|| Message::new(Role::System, vec![Content::new_text(text)]))
}

impl ModelJob {
    pub fn new(input: &[Message], contexts: &[Message], model: Model, router: Arc<Router>) -> Self {
        Self {
            input: input.to_vec(),
            contexts: contexts.to_vec(),
            rules: rules_of(&model),
            model,
            router,
        }
    }

    fn streaming(&self) -> bool {
        self.model
            .config
            .as_ref()
            .and_then(|config| config.get("stream"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn run_inner(self, ctx: TaskContext) -> impl Stream<Item = Result<ModelEvent>> + Send {
        let streaming = self.streaming();
        let Self {
            model,
            mut input,
            mut contexts,
            router,
            rules,
        } = self;
        let adapter = adapter_of(model.adapter);
        log::debug!(
            "[ModelJob] adapter={}\n{}\n\n{}\n\n",
            model,
            adapter.kind(),
            Lines(input.last().map(slice::from_ref).unwrap_or_default())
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
            contexts.append(&mut input);
            let mut body = adapter
                .body(
                    &model,
                    &contexts,
                    (!tools.is_empty()).then_some(tools.as_slice()),
                )
                .await?;
            if let Some(rules) = rules {
                apply_rules_to_body(&rules, &model, &mut body)?;
            }
            let mut chunks: BoxStream<'_, std::result::Result<Chunk, ProviderError>> = if streaming {
                let chunks = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield ModelEvent::Finish(absorber.finish().into());
                        return
                    },
                    chunks = once_stream(adapter.as_ref(), &model, body) => chunks,
                };
                chunks?
            } else {
                let message = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield ModelEvent::Finish(absorber.finish().into());
                        return
                    },
                    message = once(adapter.as_ref(), &model, body) => message,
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
    async fn run(mut self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let router = self.router.clone();

        // todo 需要一个机制, 让首次注入系统消息成为一种普通情况,而不是一个if特例
        let input = if self.contexts.is_empty()
            && self.model.adapter.is_llm()
            && let Some(system) = system_message(router.resources())
        {
            self.input.insert(0, system);
            // todo 上下文和input修改链 chain 调用, mod scripts ?
            // 资源更新了,skills/prompt 删除了,新增了 怎么通知? 在User层发送 <system-reminder>
            Some(self.input.clone())
        } else {
            None
        };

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
                            input,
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
