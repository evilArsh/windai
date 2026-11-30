use super::{Task, TaskContext};
use crate::router::Router;
use crate::tree::event::Event;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;
use wind_ai::{Content, Message, Role};

pub struct ToolCallJob {
    call_id: String,
    name: String,
    arguments: Value,
    router: Arc<Router>,
}

impl ToolCallJob {
    pub fn new(call_id: String, name: String, arguments: Value, router: Arc<Router>) -> Self {
        Self {
            call_id,
            name,
            arguments,
            router,
        }
    }
}

#[async_trait::async_trait]
impl Task for ToolCallJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let Self {
            call_id,
            name,
            arguments,
            router,
        } = *self;
        let event = match router.call(&name, arguments).await {
            Ok(value) => Event::Completed {
                node,
                job,
                result: Message::new(Role::Tool, vec![Content::new_tool_result(call_id, value)]),
                plan: Default::default(),
            },
            Err(error) => {
                log::error!("tool {name} failed on node {node} job {job}: {error}");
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
