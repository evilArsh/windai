use super::{JobId, NodeId, Phase, plan::Plan};
use crate::block::BlockDelta;
use crate::context::Context;
use ai::Message;
use serde_json::Value;

/// 对外事件
#[derive(Debug, Clone)]
pub enum TreeEvent {
    NodeCreated {
        node: NodeId,
        parent: Option<NodeId>,
    },
    ApprovalRequested {
        node: NodeId,
        call_id: String,
        tool: String,
        args: Value,
    },
    PhaseChanged {
        node: NodeId,
        to: Phase,
        error: Option<String>,
    },
    Sealed {
        root: NodeId,
    },
    Partial {
        node: NodeId,
        delta: Vec<BlockDelta>,
    },
    Done {
        node: NodeId,
        content: Message,
    },
}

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
        /// todo: 被外部修改后的 task_pending, 用于替换为新的上下文
        input: Option<Vec<Context>>,
    },
    Failed {
        node: NodeId,
        job: Option<JobId>,
        error: String,
    },

    Recovered {
        node: NodeId,
    },

    Partial {
        node: NodeId,
        job: JobId,
        delta: Vec<BlockDelta>,
    },
}

impl Event {
    pub fn node(&self) -> Option<NodeId> {
        match self {
            Event::Enqueue { node, .. } | Event::AppendPrompt { node, .. } => *node,
            Event::Abort { node, .. }
            | Event::Approve { node, .. }
            | Event::Deny { node, .. }
            | Event::Completed { node, .. }
            | Event::Failed { node, .. }
            | Event::Partial { node, .. }
            | Event::Recovered { node } => Some(*node),
        }
    }
}

#[derive(Debug)]
pub enum Effect {
    Launch { node: NodeId },
    Stop { node: NodeId, job: JobId },
    Publish(TreeEvent),
}
