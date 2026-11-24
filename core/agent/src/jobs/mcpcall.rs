use std::sync::Arc;

use super::{Task, TaskContext};
use crate::tool::ToolCaller;
use crate::tree::event::Event;
use serde_json::Value;
use tokio::sync::mpsc;
use wind_ai::{Content, Message, Role};

/// 外部 MCP 工具调用, 连接尚未接入
pub struct McpCallJob {
    pub call_id: String,
    pub caller: Arc<dyn ToolCaller>,
    /// 工具参数
    pub arguments: Value,
}

impl McpCallJob {
    pub fn new(call_id: String, caller: Arc<dyn ToolCaller>, arguments: Value) -> Self {
        log::debug!(
            "[New McpCallJob]\ncall_id: {}\nname: {}\narguments: {}",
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
impl Task for McpCallJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        log::debug!(
            "[McpCallJob]\ncall_id: {:?}, name: {:?}, arguments: {:?}",
            self.call_id,
            self.caller.name(),
            self.arguments
        );
        let node = ctx.node;
        let job = ctx.job;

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
                    "[McpCallJob] tool {} failed on node {node} job {job}: {error}",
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
