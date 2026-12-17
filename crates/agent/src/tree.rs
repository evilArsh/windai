pub mod event;
mod node;
pub mod phase;
mod reduce;
mod report;

use crate::context::Context;
use crate::handler::TaskSource;
pub use node::{Node, Outcome, Pending, Plan, Spawn, SpawnTarget, Step};
pub use phase::Phase;
pub use report::{NodeStatus, TaskResult, TaskSnapshot, WaitingFor};
use std::collections::BTreeMap;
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

    pub fn all_children_terminal(&self, id: NodeId) -> bool {
        let Some(node) = self.node(id) else {
            return true;
        };
        node.children().iter().all(|child| {
            self.node(*child).is_none_or(|node| {
                node.spawn().is_some_and(Spawn::is_detached) || node.phase().is_terminal()
            })
        })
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
        self.ancestors(node).all(Node::restorable)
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
        self.publish(&Context::phase(node, phase));
    }

    pub(crate) fn insert_node(
        &mut self,
        parent: Option<NodeId>,
        phase: Phase,
        spawn: Option<Spawn>,
    ) -> Option<NodeId> {
        if let Some(parent_id) = parent
            && !self.nodes.contains_key(&parent_id)
        {
            log::warn!("[tree] unknown parent ignored: {parent_id}");
            return None;
        }
        let node_id = self.next_node_id();
        let fork = spawn.as_ref().is_some_and(|spawn| spawn.options.fork);
        let mut node = Node::new(
            node_id,
            parent,
            phase,
            chrono::Utc::now().timestamp_millis(),
        );
        if phase.is_suspended() || spawn.as_ref().is_some_and(Spawn::is_call) {
            node.set_anchor(
                parent
                    .and_then(|id| self.ancestors(id).find_map(Node::anchor))
                    .map(str::to_owned),
            );
        }
        node.set_spawn(spawn);
        if fork && let Some(parent) = parent.and_then(|parent| self.node(parent)) {
            let entries = parent.contexts().entries();
            let anchor = entries.iter().rposition(|context| {
                context
                    .message_data()
                    .is_some_and(|message| message.role.is_user())
            });
            // inherit only the rounds the parent already completed
            if let Some(index) = anchor {
                node.extend_contexts(entries[..index].iter().cloned());
                node.set_fork_upto(Some(entries[index].id.clone()));
            }
        }
        self.nodes.insert(node_id, node);
        if phase.is_busy() {
            self.active += 1;
        }
        match parent {
            Some(parent_id) => {
                if let Some(parent) = self.node_mut(parent_id) {
                    parent.push_child(node_id);
                }
            }
            None => {
                if self.root.is_none() {
                    self.root = Some(node_id);
                }
            }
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
