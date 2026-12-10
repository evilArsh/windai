use super::{JobId, NodeId, Plan};
use crate::block::BlockDelta;
use crate::context::Context;
use ai::Message;
use serde_json::Value;

#[derive(Debug)]
pub enum Event {
    Shutdown,
    RecordFailed {
        context: Context,
        error: String,
    },
    Select {
        node: NodeId,
        tool: String,
    },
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
    Record(Context),
    Select { node: NodeId },
    Launch { node: NodeId, params: Option<Value> },
    Stop { node: NodeId, job: JobId },
}
