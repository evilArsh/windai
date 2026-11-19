use super::{Task, TaskContext};
use crate::tree::event::Event;
use serde_json::Value;
use tokio::sync::mpsc;

/// 外部 MCP 工具调用, 连接尚未接入
pub struct McpCallTask {
    pub call_id: String,
    pub server: String,
    pub tool: String,
    /// 工具参数
    pub arguments: Value,
}

impl McpCallTask {
    pub fn new(call_id: String, server: String, tool: String, arguments: Value) -> Self {
        Self {
            call_id,
            server,
            tool,
            arguments,
        }
    }
}

#[async_trait::async_trait]
impl Task for McpCallTask {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        log::warn!(
            "[McpCallTask] server {} is not connected, tool {} of call {} is dropped",
            self.server,
            self.tool,
            self.call_id
        );
        let event = Event::Failed {
            node: ctx.node,
            job: Some(ctx.job),
            error: format!("mcp server is not connected: {}", self.server),
        };
        let _ = event_tx.send(event).await;
    }
}
