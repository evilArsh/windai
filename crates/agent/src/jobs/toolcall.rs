use super::{Task, TaskContext};
use crate::error::{CoreError, Result};
use crate::router::Router;
use crate::tools::ToolId;
use crate::tree::event::Event;
use ai::{Content, Message, Role};
use async_stream::try_stream;
use futures::{Stream, StreamExt};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;

pub struct ToolCallJob {
    call_id: String,
    tool: String,
    arguments: Value,
    router: Arc<Router>,
}

impl ToolCallJob {
    pub fn new(call_id: String, tool: String, arguments: Value, router: Arc<Router>) -> Self {
        Self {
            call_id,
            tool,
            arguments,
            router,
        }
    }

    fn run_inner(self, ctx: TaskContext) -> impl Stream<Item = Result<Event>> + Send {
        let Self {
            call_id,
            tool,
            arguments,
            router,
        } = self;
        let node = ctx.node;
        let job = ctx.job;
        try_stream! {
            let id = ToolId::from_name(&tool)
                .filter(|id| id.is_valid())
                .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool}")))?;
            let host = router
                .host(id.source())
                .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool}")))?;
            // todo: extend streamable tool call
            let content = host.call(id.name(), arguments).await?;
            yield Event::Completed {
                node,
                job,
                result: Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(call_id.as_str(), content)],
                ),
                plan: None,
            };
        }
    }
}

#[async_trait::async_trait]
impl Task for ToolCallJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let mut events = Box::pin((*self).run_inner(ctx));
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    log::error!("[jobs] tool call failed on node {node} job {job}: {error}");
                    Event::Failed {
                        node,
                        job: Some(job),
                        error: error.to_string(),
                    }
                }
            };
            let _ = event_tx.send(event).await;
        }
    }
}
