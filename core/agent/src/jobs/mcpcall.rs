use std::sync::Arc;

use super::{TOOL_CALL_TIMEOUT, Task, TaskContext};
use crate::tool::McpCaller;
use crate::tree::event::Event;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::timeout;
use wind_ai::{Content, Message, Role};

/// 外部 MCP 工具调用, 连接尚未接入
pub struct McpCallJob {
    call_id: String,
    call_name: String,
    caller: Arc<dyn McpCaller>,
    /// 工具参数
    arguments: Value,
}

impl McpCallJob {
    pub fn new(
        call_id: String,
        call_name: String,
        arguments: Value,
        caller: Arc<dyn McpCaller>,
    ) -> Self {
        log::debug!(
            "[New McpCallJob]\ncall_id: {}\nname: {}\narguments: {}",
            call_id,
            call_name,
            arguments
        );
        Self {
            call_id,
            call_name,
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
            self.call_name,
            self.arguments
        );
        let node = ctx.node;
        let job = ctx.job;

        let Self {
            call_id,
            caller,
            arguments,
            call_name,
        } = *self;

        let event = match timeout(TOOL_CALL_TIMEOUT, caller.call(&call_name, arguments)).await {
            Ok(Ok(value)) => Event::Completed {
                node,
                job,
                result: Message::new(Role::Tool, vec![Content::new_tool_result(call_id, value)]),
            },
            Ok(Err(error)) => {
                log::error!(
                    "[McpCallJob] tool {} failed on node {node} job {job}: {error}",
                    call_name
                );
                Event::Failed {
                    node,
                    job: Some(job),
                    error: error.to_string(),
                }
            }
            Err(_) => {
                let error = format!("tool {call_name} timed out after {TOOL_CALL_TIMEOUT:?}");
                log::error!("[McpCallJob] {error} on node {node} job {job}");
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
