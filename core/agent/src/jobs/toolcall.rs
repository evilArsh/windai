use super::{TOOL_CALL_TIMEOUT, Task, TaskContext};
use crate::tool::BuiltinCaller;
use crate::tree::event::Event;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::time::timeout;
use wind_ai::{Content, Message, Role};

/// 进程内工具调用
pub struct ToolCallJob {
    call_id: String,
    caller: Arc<dyn BuiltinCaller>,
    /// 工具参数
    arguments: Value,
}

impl ToolCallJob {
    pub fn new(call_id: String, caller: Arc<dyn BuiltinCaller>, arguments: Value) -> Self {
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

        let event = match timeout(TOOL_CALL_TIMEOUT, caller.call(arguments)).await {
            Ok(Ok(value)) => Event::Completed {
                node,
                job,
                result: Message::new(Role::Tool, vec![Content::new_tool_result(call_id, value)]),
            },
            Ok(Err(error)) => {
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
            Err(_) => {
                let error = format!(
                    "tool {} timed out after {TOOL_CALL_TIMEOUT:?}",
                    caller.name()
                );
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
