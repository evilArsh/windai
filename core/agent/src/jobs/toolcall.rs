use super::{Task, TaskContext};
use crate::tool::builtin::Builtin;
use crate::tree::event::Event;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;
use wind_ai::{Content, Message, Role};

/// 进程内工具调用
pub struct ToolCallTask {
    pub call_id: String,
    pub builtin: Arc<dyn Builtin>,
    /// 工具参数
    pub arguments: Value,
}

impl ToolCallTask {
    pub fn new(call_id: String, builtin: Arc<dyn Builtin>, arguments: Value) -> Self {
        Self {
            call_id,
            builtin,
            arguments,
        }
    }
}

#[async_trait::async_trait]
impl Task for ToolCallTask {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let cancel = ctx.cancel.clone();
        let Self {
            call_id,
            builtin,
            arguments,
        } = *self;
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => Event::Aborted {
                node,
                job,
                result: Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(
                        call_id,
                        Value::String("aborted".to_string()),
                    )],
                ),
            },
            outcome = builtin.call(arguments) => match outcome {
                Ok(value) => Event::Completed {
                    node,
                    job,
                    result: Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(call_id, value)],
                    ),
                },
                Err(error) => {
                    log::error!(
                        "[ToolCallTask] tool {} failed on node {node} job {job}: {error}",
                        builtin.name()
                    );
                    Event::Failed {
                        node,
                        job: Some(job),
                        error: error.to_string(),
                    }
                }
            },
        };
        let _ = event_tx.send(event).await;
    }
}
