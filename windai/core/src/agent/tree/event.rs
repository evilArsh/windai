use crate::agent::{Input, SpawnRequest};
use crate::llm::domain::{LlmSpec, WaitAnswer};

use super::{JobId, NodeId, phase::CancelOrigin, view::TreeEvent};

#[derive(Debug)]
pub enum Event {
    Spawn {
        id: NodeId,
        parent: Option<NodeId>,
        spec: LlmSpec,
        detached: bool,
    },
    Enqueue {
        node: NodeId,
        spec: LlmSpec,
    },
    Deliver {
        node: NodeId,
    },
    Resume {
        node: NodeId,
        input: WaitAnswer,
    },
    CancelRequest {
        root: NodeId,
        origin: CancelOrigin,
    },
    Suspended {
        node: NodeId,
        job: JobId,
        external_wait_id: i64,
    },
    Spawned {
        node: NodeId,
        job: JobId,
        spawn: Vec<SpawnRequest>,
    },
    Completed {
        node: NodeId,
        job: JobId,
    },
    Failed {
        node: NodeId,
        job: JobId,
        error: String,
    },
    Aborted {
        node: NodeId,
        job: JobId,
    },
    Recovered {
        node: NodeId,
    },
}

impl Event {
    pub fn node(&self) -> Option<NodeId> {
        match self {
            Event::Spawn { parent, .. } => *parent,
            Event::Enqueue { node, .. }
            | Event::Deliver { node }
            | Event::Resume { node, .. }
            | Event::CancelRequest { root: node, .. }
            | Event::Suspended { node, .. }
            | Event::Spawned { node, .. }
            | Event::Completed { node, .. }
            | Event::Failed { node, .. }
            | Event::Aborted { node, .. }
            | Event::Recovered { node } => Some(*node),
        }
    }

    pub fn reopens(&self) -> bool {
        matches!(self, Event::Spawn { .. } | Event::Enqueue { .. })
    }

    pub fn bypasses_entry_absorption(&self) -> bool {
        matches!(
            self,
            Event::CancelRequest { .. } | Event::Recovered { .. } | Event::Deliver { .. }
        )
    }
}

#[derive(Debug)]
pub enum Effect {
    Launch {
        node: NodeId,
        job: JobId,
        input: Input,
    },
    Stop {
        node: NodeId,
        job: JobId,
    },
    Persist {
        node: NodeId,
    },
    Publish(TreeEvent),
    Deliver {
        node: NodeId,
    },
}
