use super::{JobId, NodeId, Plan};
use crate::block::BlockDelta;
use crate::context::{Context, ModelId};
use ai::{Message, Usage};
use tools::ToolDelta;

#[derive(Debug)]
pub enum Event {
    Shutdown,
    RecordFailed {
        node: NodeId,
        structural: bool,
        error: String,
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
    Select {
        node: NodeId,
        model: ModelId,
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
    Usage {
        node: NodeId,
        job: JobId,
        usage: Usage,
    },
    ToolDelta {
        node: NodeId,
        job: JobId,
        call_id: String,
        delta: Vec<ToolDelta>,
    },
    Delta {
        node: NodeId,
        job: JobId,
        delta: Vec<BlockDelta>,
    },
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "short-lived queue of mostly records"
)]
pub enum Effect {
    Record(Context),
    Launch { node: NodeId },
    Stop { node: NodeId, job: JobId },
}
