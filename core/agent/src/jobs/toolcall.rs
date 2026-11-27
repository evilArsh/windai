use super::{TOOL_CALL_TIMEOUT, Task, TaskContext};
use crate::router::Route;
use crate::tree::event::Event;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::time::timeout;
use wind_ai::{Content, Message, Role};

pub struct ToolCallJob {
    call_id: String,
    route: Arc<Route>,
    arguments: Value,
}

impl ToolCallJob {
    pub fn new(call_id: String, route: Arc<Route>, arguments: Value) -> Self {
        Self {
            call_id,
            route,
            arguments,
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
            route,
            arguments,
        } = *self;
        let name = &route.name;
        let event = match timeout(TOOL_CALL_TIMEOUT, route.call(arguments)).await {
            Ok(Ok(value)) => Event::Completed {
                node,
                job,
                result: Message::new(Role::Tool, vec![Content::new_tool_result(call_id, value)]),
                plan: Default::default(),
            },
            Ok(Err(error)) => {
                log::error!("tool {name} failed on node {node} job {job}: {error}");
                Event::Failed {
                    node,
                    job: Some(job),
                    error: error.to_string(),
                }
            }
            Err(_) => {
                let error = format!("tool {name} timed out after {TOOL_CALL_TIMEOUT:?}");
                log::error!("[ToolCallJob] {error} on node {node} job {job}");
                Event::Failed {
                    node,
                    job: Some(job),
                    error,
                }
            }
        };
        let _ = event_tx.send(event).await;
    }
}
