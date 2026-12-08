use super::{JobId, NodeId, Plan};
use crate::block::BlockDelta;
use ai::Message;
use serde_json::Value;

#[derive(Debug)]
pub enum Event {
    Enqueue {
        node: Option<NodeId>,
        input: Message,
    },
    AppendPrompt {
        node: Option<NodeId>,
        prompt: Message,
    },
    Approve {
        node: NodeId,
        call_id: String,
    },
    Deny {
        node: NodeId,
        call_id: String,
        reason: String,
    },
    Abort {
        node: NodeId,
    },
    Completed {
        node: NodeId,
        job: JobId,
        result: Message,
        plan: Option<Plan>,
    },
    Failed {
        node: NodeId,
        job: Option<JobId>,
        error: String,
    },
    Delta {
        node: NodeId,
        job: JobId,
        delta: Vec<BlockDelta>,
    },
}

#[derive(Debug)]
pub enum Effect {
    /// 派发节点的任务, params 是外部工具调用的入参
    Launch { node: NodeId, params: Option<Value> },
    /// 停止节点的任务
    Stop { node: NodeId, job: JobId },
}
