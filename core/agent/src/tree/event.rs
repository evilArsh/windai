use super::{JobId, NodeId, Phase};
use crate::block::BlockDelta;
use wind_ai::Message;

/// 对外事件
#[derive(Debug, Clone)]
pub enum TreeEvent {
    NodeCreated {
        node: NodeId,
        parent: Option<NodeId>,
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
    Resume {
        node: NodeId,
    },
    Abort {
        node: NodeId,
    },

    Suspended {
        node: NodeId,
        job: JobId,
    },
    Completed {
        node: NodeId,
        job: JobId,
        result: Message,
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
            Event::Resume { node, .. }
            | Event::Abort { node, .. }
            | Event::Suspended { node, .. }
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
