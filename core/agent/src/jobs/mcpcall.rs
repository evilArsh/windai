use std::sync::Arc;

use super::{Task, TaskContext};
use crate::tool::ToolCaller;
use crate::tree::event::Event;
use serde_json::Value;
use tokio::sync::mpsc;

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
            "[MCP Call]\ncall_id: {:?}, name: {:?}, arguments: {:?}",
            self.call_id,
            self.caller.name(),
            self.arguments
        );

        log::warn!(
            "[McpCallTask] tool {} is not connected, call {} is dropped",
            self.caller.name(),
            self.call_id
        );
        let event = Event::Failed {
            node: ctx.node,
            job: Some(ctx.job),
            error: format!("mcp server is not connected: {}", self.caller.name()),
        };
        let _ = event_tx.send(event).await;
    }
}
