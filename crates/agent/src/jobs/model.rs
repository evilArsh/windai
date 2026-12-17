use super::{Job, TaskContext};
use crate::block::BlockAbsorb;
use crate::context::{Contexts, Kind};
use crate::error::{CoreError, Result};
use crate::handler::Command;
use crate::jobs::Lines;
use crate::router::{RegisteredModel, Router};
use crate::rule::{apply_rules_to_body, context_of};
use crate::tree::event::Event;
use ai::{Body, Chunk, Message, Role, Tools, adapter_of, once, once_stream};
use futures::StreamExt;
use serde_json::Value;
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;
use std::{mem, slice};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

pub struct ModelJob {
    registered: Arc<RegisteredModel>,
    contexts: Arc<Contexts>,
    router: Arc<Router>,
}

impl ModelJob {
    pub fn new(
        contexts: Arc<Contexts>,
        registered: Arc<RegisteredModel>,
        router: Arc<Router>,
    ) -> Self {
        Self {
            registered,
            contexts,
            router,
        }
    }

    async fn request(
        &self,
        ctx: TaskContext,
        tools: &[Tools],
        event_tx: &mpsc::Sender<Command>,
    ) -> Result<Message> {
        let mut model = Cow::Borrowed(self.registered.model());
        let mut context = Cow::Borrowed(self.registered.context());
        if let Some(config) = ctx.config.filter(|map| !map.is_empty()) {
            model.to_mut().config.get_or_insert_default().extend(config);
            if self.registered.rules().is_some() {
                context = Cow::Owned(context_of(&model));
            }
        }
        let adapter = adapter_of(model.adapter);
        let messages = self.contexts.messages();
        log::debug!(
            "[ModelJob] model={model}\n{}\n\n{}\n\n",
            adapter.kind(),
            Lines(messages.last().map(slice::from_ref).unwrap_or_default())
        );
        log::debug!("[ModelJob] tools=\n{}", Lines(tools));
        let mut body = adapter
            .body(&model, &messages, (!tools.is_empty()).then_some(tools))
            .await?;
        if let Some(rules) = self.registered.rules() {
            apply_rules_to_body(rules, &context, &mut body)?;
        }
        if !matches!(&body, Body::Json(value) if value.get("stream").and_then(Value::as_bool) == Some(true))
        {
            return Ok(once(adapter.as_ref(), &model, body).await?);
        }

        let mut chunks = once_stream(adapter.as_ref(), &model, body).await?;
        let mut absorber = BlockAbsorb::new(Role::Assistant);
        let mut pending = Vec::new();
        let mut flush = interval(FLUSH_INTERVAL);
        flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let send = |delta| async move {
            event_tx
                .send(Command::Event(Event::Delta {
                    node: ctx.node,
                    job: ctx.job,
                    delta,
                }))
                .await
                .map_err(|_| CoreError::Closed)
        };
        let outcome = loop {
            tokio::select! {
                biased;
                _ = flush.tick(), if !pending.is_empty() => {
                    send(mem::take(&mut pending)).await?;
                }
                chunk = chunks.next() => match chunk {
                    Some(Ok(Chunk::Delta(delta))) => {
                        pending.extend(absorber.absorb_delta(delta));
                    }
                    Some(Ok(Chunk::Full(message))) => break Ok(Some(message)),
                    Some(Ok(Chunk::Done)) | None => break Ok(None),
                    Some(Err(error)) => break Err(error),
                },
            }
        };
        if !pending.is_empty() {
            send(pending).await?;
        }
        Ok(outcome?.unwrap_or_else(|| absorber.finish().into()))
    }
}

#[async_trait::async_trait]
impl Job for ModelJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Command>) {
        let node = ctx.node;
        let job = ctx.job;
        let tools = self.router.prepare_tools();
        let event = match self.request(ctx, &tools.declarations, &event_tx).await {
            Ok(message) => {
                let plan = tools.plan(&message);
                let mut result = Kind::message(message);
                if let Kind::Message { model, adapter, .. } = &mut result {
                    let current = self.registered.model();
                    *model = Some(current.into());
                    *adapter = Some(current.adapter);
                }
                Event::Completed {
                    node,
                    job,
                    result,
                    plan: Some(plan),
                }
            }
            Err(error) => {
                log::error!("[job] model run failed on node {node} job {job}: {error}");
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
