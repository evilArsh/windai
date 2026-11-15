use super::{NodeId, phase::Phase};
use crate::agent::events::AgentDetail;

#[derive(Debug, Clone)]
pub enum TreeEvent {
    NodeCreated {
        node: NodeId,
        parent: Option<NodeId>,
    },
    PhaseChanged {
        node: NodeId,
        to: Phase,
        detail: Option<AgentDetail>,
    },
    Sealed {
        root: NodeId,
    },
}
