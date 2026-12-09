pub mod event;
mod node;
pub mod phase;
mod reduce;

use crate::context::Context;
use crate::log::{Log, fold};
pub use node::{ModelRun, Node, Plan, Spawn, Step, ToolCall};
pub use phase::Phase;
use std::{collections::BTreeMap, path::Path};
use tokio::sync::broadcast;

pub type NodeId = i64;
pub type JobId = i64;

pub struct Tree {
    nodes: BTreeMap<NodeId, Node>,
    root: Option<NodeId>,
    node_seq: NodeId,
    job_seq: JobId,
    /// 非终止节点数
    active: usize,
    /// 会话日志
    log: Log,
    /// 全部日志的推送端
    events: broadcast::Sender<Context>,
}

impl Tree {
    pub fn open(path: impl AsRef<Path>, events: broadcast::Sender<Context>) -> Self {
        let path = path.as_ref().to_path_buf();
        let entries = Log::read(&path);
        let mut tree = Self::with_log(Log::open(path), events);
        tree.restore(fold(entries));
        tree
    }

    pub fn in_memory(events: broadcast::Sender<Context>) -> Self {
        Self::with_log(Log::memory(), events)
    }

    pub fn with_log(log: Log, events: broadcast::Sender<Context>) -> Self {
        Self {
            nodes: BTreeMap::new(),
            root: None,
            node_seq: 0,
            job_seq: 0,
            active: 0,
            log,
            events,
        }
    }

    /// 树所有节点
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
                    .is_none_or(|node| !node.spawn().is_some_and(Spawn::is_detached))
            })
            .collect()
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

    /// 选定服务节点的模型
    pub(crate) fn select(&mut self, node: NodeId, tool: String) {
        if let Some(current) = self.node_mut(node) {
            current.set_tool(tool.clone());
        }
        self.publish(&Context::select(node, tool));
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
        match (before.is_terminal(), phase.is_terminal()) {
            (false, true) => {
                debug_assert!(self.active > 0, "active node count underflow");
                self.active -= 1;
            }
            (true, false) => self.active += 1,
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
        let fork = spawn.as_ref().is_some_and(Spawn::need_fork);
        let mut node = Node::new(node_id, parent, phase);
        node.set_spawn(spawn);
        if fork && let Some(parent) = parent.and_then(|parent| self.node(parent)) {
            let entries = parent.contexts().entries();
            let anchor = entries.iter().rposition(|context| {
                context
                    .message_data()
                    .is_some_and(|message| message.role.is_user())
            });
            // 只继承父节点已完成的轮次
            if let Some(index) = anchor.filter(|index| *index > 0) {
                node.extend_contexts(entries[..index].iter().cloned());
                node.set_fork_upto(Some(entries[index].id.clone()));
            }
        }
        self.nodes.insert(node_id, node);
        if !phase.is_terminal() {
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

    pub(crate) fn restore(&mut self, nodes: Vec<Node>) {
        self.nodes.clear();
        self.root = None;
        self.node_seq = 0;
        self.job_seq = 0;
        for node in nodes {
            self.node_seq = self.node_seq.max(node.id());
            if node.parent().is_none() && self.root.is_none() {
                self.root = Some(node.id());
            }
            self.nodes.insert(node.id(), node);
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
