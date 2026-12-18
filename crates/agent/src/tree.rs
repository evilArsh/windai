pub mod event;
mod node;
pub mod phase;
mod reduce;
mod report;
mod spawn;

use crate::context::{Context, Kind};
use crate::handler::TaskSource;
pub use node::{Node, Outcome, Pending, Plan, Step, Turn};
pub use phase::Phase;
pub use report::{TaskResult, TaskSnapshot};
pub use spawn::{Spawn, SpawnInfo};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::broadcast;

pub type NodeId = i64;
pub type JobId = i64;

pub fn is_busy(nodes: &[Node]) -> bool {
    nodes.iter().any(|node| node.phase().is_busy())
}

pub struct Tree {
    source: Option<Arc<dyn TaskSource>>,
    nodes: BTreeMap<NodeId, Node>,
    job_seq: JobId,
    /// Sender of every log entry
    events: broadcast::Sender<Context>,
}

impl Tree {
    pub fn new(events: broadcast::Sender<Context>) -> Self {
        Self {
            source: None,
            nodes: BTreeMap::new(),
            job_seq: 0,
            events,
        }
    }

    pub(crate) fn source(&self) -> Option<&dyn TaskSource> {
        self.source.as_deref()
    }

    pub(crate) fn set_source(&mut self, source: Arc<dyn TaskSource>) {
        self.source = Some(source);
    }

    /// All nodes of the tree
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    pub(crate) fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(&id)
    }

    pub fn root(&self) -> Option<NodeId> {
        self.nodes()
            .find(|node| node.parent().is_none())
            .map(Node::id)
    }

    pub fn all_node_ids(&self) -> Vec<NodeId> {
        self.nodes.keys().copied().collect()
    }

    pub fn is_quiescent(&self) -> bool {
        !self.nodes().any(|node| node.phase().is_busy())
    }

    pub fn subtree_post_order(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![(root, false)];
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                out.push(id);
                continue;
            }
            stack.push((id, true));
            if let Some(node) = self.node(id) {
                for child in node.children().iter().rev() {
                    stack.push((*child, false));
                }
            }
        }
        out
    }

    pub(crate) fn ancestors(&self, node: NodeId) -> impl Iterator<Item = &Node> {
        std::iter::successors(self.node(node), |node| {
            node.parent().and_then(|id| self.node(id))
        })
    }

    pub(crate) fn set_phase(&mut self, node: NodeId, phase: Phase) {
        if let Some(current) = self.node_mut(node) {
            current.set_phase(phase);
            self.publish(node, Kind::Phase { to: phase });
        }
    }

    pub(crate) fn insert_node(
        &mut self,
        parent: Option<NodeId>,
        spawn: Option<Arc<SpawnInfo>>,
    ) -> Option<NodeId> {
        let node_id = self
            .nodes
            .keys()
            .next_back()
            .copied()
            .unwrap_or_default()
            .checked_add(1)?;
        let caller = match parent {
            Some(id) => Some(self.node_mut(id)?),
            None => None,
        };
        let mut node = Node::new(
            node_id,
            parent,
            chrono::Utc::now().timestamp_millis(),
            Turn::generate(caller.as_ref().map(|parent| parent.turn_id().clone())),
            spawn,
        );
        if let Some(parent) = caller {
            node.inherit(parent);
            parent.push_child(node_id);
        }
        self.nodes.insert(node_id, node);
        Some(node_id)
    }

    pub fn restore(nodes: Vec<Node>, events: broadcast::Sender<Context>) -> Self {
        let mut tree = Self::new(events);
        for node in nodes {
            tree.job_seq = tree.job_seq.max(node.job().unwrap_or_default());
            tree.nodes.insert(node.id(), node);
        }
        tree
    }

    pub(crate) fn next_job_id(&mut self) -> JobId {
        self.job_seq = self.job_seq.saturating_add(1);
        self.job_seq
    }
}
