use super::{Task, TaskContext};
use crate::tool::ToolCaller;
use crate::tree::event::Event;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;
use wind_ai::{Content, Message, Role};

/// 进程内工具调用
pub struct ToolCallJob {
    pub call_id: String,
    pub caller: Arc<dyn ToolCaller>,
    /// 工具参数
    pub arguments: Value,
}

impl ToolCallJob {
    pub fn new(call_id: String, caller: Arc<dyn ToolCaller>, arguments: Value) -> Self {
        log::debug!(
            "[New ToolCallJob]\ncall_id: {}\nname: {}\narguments: {}",
            call_id,
            caller.name(),
            arguments
        );
        Self {
            call_id,
            caller,
            arguments,
        }
    }
}

#[async_trait::async_trait]
impl Task for ToolCallJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;

        log::debug!(
            "[ToolCallJob]\ncall_id: {:?}, name: {:?}, arguments: {:?}",
            self.caller.name(),
            self.call_id,
            self.arguments
        );

        let Self {
            call_id,
            caller,
            arguments,
        } = *self;

        let event = match caller.call(arguments).await {
            Ok(value) => Event::Completed {
                node,
                job,
                result: Message::new(Role::Tool, vec![Content::new_tool_result(call_id, value)]),
            },
            Err(error) => {
                log::error!(
                    "[ToolCallJob] tool {} failed on node {node} job {job}: {error}",
                    caller.name()
                );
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
