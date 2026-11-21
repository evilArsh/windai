use super::{JobId, NodeId, Phase};
use crate::block::BlockDelta;
use wind_ai::{Content, Message};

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
    Spawn {
        /// 子任务路由, 未指定时默认走 LLM 路由
        route: Option<String>,
        parent: Option<NodeId>,
        input: Vec<Content>,
        detached: bool,
    },
    Enqueue {
        node: NodeId,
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
    Aborted {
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
            Event::Spawn { parent, .. } => Some(*parent)?,
            Event::Enqueue { node, .. }
            | Event::Resume { node, .. }
            | Event::Abort { node, .. }
            | Event::Suspended { node, .. }
            | Event::Completed { node, .. }
            | Event::Failed { node, .. }
            | Event::Aborted { node, .. }
            | Event::Partial { node, .. }
            | Event::Recovered { node } => Some(*node),
        }
    }

    pub fn reopens(&self) -> bool {
        matches!(self, Event::Spawn { .. } | Event::Enqueue { .. })
    }

    pub fn bypasses_entry_absorption(&self) -> bool {
        matches!(self, Event::Abort { .. } | Event::Recovered { .. })
    }
}

#[derive(Debug)]
pub enum Effect {
    Launch { node: NodeId },
    Stop { node: NodeId, job: JobId },
    Publish(TreeEvent),
}
