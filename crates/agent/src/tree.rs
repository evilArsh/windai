pub mod event;
mod node;
pub mod phase;
pub mod plan;
pub mod reduce;

use crate::context::Context;
use ai::{Message, Role};
pub use phase::Phase;
use plan::Input;
use std::collections::BTreeMap;
pub type NodeId = i64;
pub type JobId = i64;

pub use node::Node;

pub struct Tree {
    nodes: BTreeMap<NodeId, Node>,
    root: Option<NodeId>,
    node_seq: NodeId,
    job_seq: JobId,
    /// 非终止节点数
    active: usize,
}

impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}

impl Tree {
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            root: None,
            job_seq: 0,
            node_seq: 0,
            active: 0,
        }
    }

    /// 树所有节点
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(&id)
    }

    pub(crate) fn set_phase(&mut self, node: NodeId, phase: Phase) {
        let Some(current) = self.nodes.get_mut(&node) else {
            return;
        };
        match (current.phase().is_terminal(), phase.is_terminal()) {
            (false, true) => {
                debug_assert!(self.active > 0, "active node count underflow");
                self.active -= 1;
            }
            (true, false) => self.active += 1,
            _ => (),
        }
        current.set_phase(phase);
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
                .filter(|node| !node.phase().is_terminal())
                .count(),
            "active node count drifted"
        );
        self.active == 0
    }

    /// 后台节点以外的全部同步子节点
    pub fn barrier_children(&self, id: NodeId) -> Vec<NodeId> {
        let Some(node) = self.node(id) else {
            return Vec::new();
        };
        node.children()
            .iter()
            .copied()
            .filter(|child| {
                self.node(*child)
                    .is_none_or(|node| !node.detached() && !node.delivered())
            })
            .collect()
    }

    pub fn all_children_terminal(&self, id: NodeId) -> bool {
        let Some(node) = self.node(id) else {
            return true;
        };
        self.all_terminal(node.children())
    }

    fn all_terminal(&self, children: &[NodeId]) -> bool {
        children.iter().all(|child| {
            self.node(*child).is_none_or(|node| {
                node.detached() || node.delivered() || node.phase().is_terminal()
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

    pub(crate) fn insert_node(
        &mut self,
        parent: Option<NodeId>,
        phase: Phase,
        call_id: Option<String>,
        tool: Option<String>,
        input: Option<Input>,
        fork: bool,
        detached: bool,
    ) -> Option<NodeId> {
        if let Some(parent_id) = parent
            && !self.nodes.contains_key(&parent_id)
        {
            log::warn!("[tree] unknown parent ignored: {parent_id}");
            return None;
        }
        let node_id = self.next_node_id();
        let mut node = Node::new(node_id, parent, phase);
        node.set_call_id(call_id);
        node.set_tool(tool);
        node.set_detached(detached);
        node.set_delivered(parent.is_none());
        if fork && let Some(parent) = parent.and_then(|parent| self.nodes.get(&parent)) {
            for context in parent.contexts().entries() {
                node.push_context(context.clone());
            }
        }
        match input {
            Some(Input::Args(params)) => node.set_call_params(Some(params)),
            Some(Input::Content(content)) if !content.is_empty() => {
                node.push_pending(Context::message(Message::new(Role::User, content)));
            }
            _ => (),
        }
        self.nodes.insert(node_id, node);
        if !phase.is_terminal() {
            self.active += 1;
        }
        match parent {
            Some(parent_id) => {
                if let Some(parent) = self.nodes.get_mut(&parent_id) {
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

    pub(crate) fn restore(&mut self, nodes: Vec<Node>) {
        self.nodes.clear();
        self.root = None;
        self.node_seq = 0;
        self.job_seq = 0;
        for mut node in nodes {
            let (id, parent) = (node.id(), node.parent());
            self.node_seq = self.node_seq.max(id);
            self.job_seq = self.job_seq.max(node.job().unwrap_or_default());
            node.set_job(None);
            self.nodes.insert(id, node);
            if parent.is_none() && self.root.is_none() {
                self.root = Some(id);
            }
        }
        self.active = self
            .nodes
            .values()
            .filter(|node| !node.phase().is_terminal())
            .count();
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
