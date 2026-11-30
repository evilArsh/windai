use super::{JobId, NodeId, Phase};
use crate::block::BlockDelta;
use crate::tools::plan::ToolPlan;
use serde_json::Value;
use wind_ai::Message;

/// 对外事件
#[derive(Debug, Clone)]
pub enum TreeEvent {
    NodeCreated {
        node: NodeId,
        parent: Option<NodeId>,
    },
    ApprovalRequested {
        node: NodeId,
        task_id: String,
        route: String,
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
    Approve {
        node: NodeId,
        task_id: String,
    },
    Deny {
        node: NodeId,
        task_id: String,
        reason: String,
    },
    Abort {
        node: NodeId,
    },

    Completed {
        node: NodeId,
        job: JobId,
        result: Message,
        plan: ToolPlan,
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
            Event::Enqueue { node, .. } => *node,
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
