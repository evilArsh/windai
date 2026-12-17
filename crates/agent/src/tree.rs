pub mod event;
mod node;
pub mod phase;
mod reduce;
mod report;

use crate::context::{Context, Kind, TurnId};
use crate::handler::TaskSource;
pub use node::{Node, Outcome, Pending, Plan, Spawn, SpawnTarget, Step};
pub use phase::Phase;
pub use report::{TaskResult, TaskSnapshot};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use tokio::sync::broadcast;

pub type NodeId = i64;
pub type JobId = i64;

pub fn is_busy(nodes: &[Node]) -> bool {
    nodes.iter().any(|node| node.phase().is_busy())
}

pub struct Tree {
    pub(crate) source: Option<Arc<dyn TaskSource>>,
    nodes: BTreeMap<NodeId, Node>,
    unrecorded: HashSet<NodeId>,
    root: Option<NodeId>,
    node_seq: NodeId,
    job_seq: JobId,
    /// Number of active nodes
    active: usize,
    /// Sender of every log entry
    events: broadcast::Sender<Context>,
}

impl Tree {
    pub fn new(events: broadcast::Sender<Context>) -> Self {
        Self {
            source: None,
            nodes: BTreeMap::new(),
            unrecorded: HashSet::new(),
            root: None,
            node_seq: 0,
            job_seq: 0,
            active: 0,
            events,
        }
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
        self.root
    }

    pub fn all_node_ids(&self) -> Vec<NodeId> {
        self.nodes.keys().copied().collect()
    }

    pub fn is_quiescent(&self) -> bool {
        debug_assert_eq!(
            self.active,
            self.nodes
                .values()
                .filter(|node| node.phase().is_busy())
                .count(),
            "active node count drifted"
        );
        self.active == 0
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

    pub fn restorable(&self, node: NodeId) -> bool {
        self.unrecorded.is_empty()
            || self
                .ancestors(node)
                .all(|node| !self.unrecorded.contains(&node.id()))
    }

    pub(crate) fn set_phase(&mut self, node: NodeId, phase: Phase) {
        let before = match self.node_mut(node) {
            Some(current) => {
                let before = current.phase();
                current.set_phase(phase);
                before
            }
            None => return,
        };
        match (before.is_busy(), phase.is_busy()) {
            (true, false) => {
                debug_assert!(self.active > 0, "active node count underflow");
                self.active -= 1;
            }
            (false, true) => self.active += 1,
            _ => (),
        }
        if phase.is_terminal()
            && let Some(parent) = self.node(node).and_then(Node::parent)
            && let Some(parent) = self.node_mut(parent)
        {
            parent.child_finished(node);
        }
        self.publish(node, Kind::Phase { to: phase });
    }

    pub(crate) fn insert_node(
        &mut self,
        parent: Option<NodeId>,
        phase: Phase,
        spawn: Option<Spawn>,
    ) -> Option<NodeId> {
        let node_id = self.next_node_id();
        let caller = match parent {
            Some(id) => Some(self.node_mut(id)?),
            None => None,
        };
        let mut node = Node::new(
            node_id,
            parent,
            phase,
            chrono::Utc::now().timestamp_millis(),
            TurnId::generate(),
            caller.as_ref().map(|parent| parent.turn_id().clone()),
            spawn,
        );
        if let Some(parent) = caller {
            node.inherit(parent);
            parent.push_child(node_id);
            if !node.spawn().is_some_and(Spawn::is_detached) {
                parent.wait_for(node_id);
            }
        } else {
            self.root.get_or_insert(node_id);
        }
        self.nodes.insert(node_id, node);
        if phase.is_busy() {
            self.active += 1;
        }
        Some(node_id)
    }

    pub fn restore(nodes: Vec<Node>, events: broadcast::Sender<Context>) -> Self {
        let mut tree = Self::new(events);
        for node in nodes {
            tree.job_seq = tree.job_seq.max(node.job().unwrap_or_default());
            tree.node_seq = tree.node_seq.max(node.id());
            if node.parent().is_none() && tree.root.is_none() {
                tree.root = Some(node.id());
            }
            tree.nodes.insert(node.id(), node);
        }
        tree.active = tree
            .nodes
            .values()
            .filter(|node| node.phase().is_busy())
            .count();
        tree
    }

    pub(crate) fn next_job_id(&mut self) -> JobId {
        self.job_seq = self.job_seq.saturating_add(1);
        self.job_seq
    }

    pub(crate) fn next_node_id(&mut self) -> NodeId {
        self.node_seq = self.node_seq.saturating_add(1);
        self.node_seq
    }
}
