// pub mod cancel;
pub mod event;
pub mod phase;
pub mod reduce;
// pub mod view;
pub use phase::Phase;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::mem;
use wind_ai::{AdapterType, Content, Message};

pub type NodeId = i64;
pub type JobId = i64;

// #[derive(
//     Debug, Clone, Copy, PartialEq, Eq, strum::AsRefStr, strum::Display, Serialize, Deserialize,
// )]
// #[serde(rename_all = "snake_case")]
// #[strum(serialize_all = "snake_case")]
// pub enum TaskKind {
//     Adapter(AdapterType),
//     ToolCall,
//     McpCall,
// }

pub struct Node {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    /// 节点能力路由名
    pub router_name: Option<String>,
    pub phase: Phase,
    pub job: Option<JobId>,
    pub detached: bool,

    /// LLM 请求上下文
    pub contexts: Vec<Message>,
    /// 待消费列表
    pub pending: Vec<Content>,
    /// 请求结果
    pub result: Option<Message>,
    pub error: Option<String>,
}

pub struct Tree {
    nodes: BTreeMap<NodeId, Node>,
    root: Option<NodeId>,
    node_seq: NodeId,
    job_seq: JobId,
}

impl Tree {
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            root: None,
            job_seq: 0,
            node_seq: 0,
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

    pub fn phase(&self, id: NodeId) -> Option<&Phase> {
        self.node(id).map(|node| &node.phase)
    }

    pub fn job_of(&self, id: NodeId) -> Option<JobId> {
        self.node(id).and_then(|node| node.job)
    }

    pub fn root(&self) -> Option<NodeId> {
        self.root
    }

    pub fn all_node_ids(&self) -> Vec<NodeId> {
        self.nodes.keys().copied().collect()
    }

    /// 树安静
    pub fn is_quiescent(&self) -> bool {
        self.nodes()
            .all(|node| node.phase.is_terminal() && node.pending.is_empty())
    }

    /// 后台节点
    pub fn is_detached(&self, id: NodeId) -> bool {
        self.node(id).is_some_and(|node| node.detached)
    }

    /// 后台节点以外的全部同步子节点
    pub fn barrier_children(&self, id: NodeId) -> Vec<NodeId> {
        let Some(node) = self.node(id) else {
            return Vec::new();
        };
        node.children
            .iter()
            .copied()
            .filter(|child| !self.is_detached(*child))
            .collect()
    }

    pub fn all_children_terminal(&self, id: NodeId) -> bool {
        let barrier = self.barrier_children(id);
        !barrier.is_empty()
            && barrier
                .iter()
                .all(|child| self.phase(*child).is_some_and(Phase::is_terminal))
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
                for child in node.children.iter().rev() {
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
        router_name: Option<String>,
        pending: Option<Vec<Content>>,
        contexts: Option<Vec<Message>>,
        detached: bool,
    ) -> Option<NodeId> {
        if let Some(parent_id) = parent
            && !self.nodes.contains_key(&parent_id)
        {
            log::warn!("[tree] unknown parent ignored: {parent_id}");
            return None;
        }
        let node_id = self.next_node_id();
        self.nodes.insert(
            node_id,
            Node {
                id: node_id,
                parent,
                router_name,
                children: Vec::new(),
                phase,
                job: None,
                detached,
                pending: pending.unwrap_or_default(),
                contexts: contexts.unwrap_or_default(),
                result: None,
                error: None,
            },
        );
        match parent {
            Some(parent_id) => {
                if let Some(node) = self.node_mut(parent_id) {
                    node.children.push(node_id);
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

    pub(crate) fn restore_node(
        &mut self,
        id: NodeId,
        parent: Option<NodeId>,
        router_name: Option<String>,
        children: Vec<NodeId>,
        phase: Phase,
        detached: bool,
        contexts: Option<Vec<Message>>,
        pending: Option<Vec<Content>>,
        result: Option<Message>,
    ) {
        self.nodes.insert(
            id,
            Node {
                id,
                parent,
                children,
                router_name,
                phase,
                job: None,
                detached,
                pending: pending.unwrap_or_default(),
                contexts: contexts.unwrap_or_default(),
                result,
                error: None,
            },
        );
        if parent.is_none() && self.root.is_none() {
            self.root = Some(id);
        }
    }

    pub(crate) fn set_phase(&mut self, id: NodeId, phase: Phase) {
        if let Some(node) = self.node_mut(id) {
            node.phase = phase;
        }
    }

    pub(crate) fn set_job(&mut self, id: NodeId, job: Option<JobId>) {
        if let Some(node) = self.node_mut(id) {
            node.job = job;
        }
    }

    pub(crate) fn next_job_id(&mut self) -> JobId {
        self.job_seq += 1;
        self.job_seq
    }

    pub(crate) fn next_node_id(&mut self) -> NodeId {
        self.node_seq += 1;
        self.node_seq
    }

    pub(crate) fn push_pending(&mut self, id: NodeId, input: Vec<Content>) {
        if let Some(node) = self.node_mut(id) {
            node.pending.extend(input);
        }
    }

    pub(crate) fn take_pending(&mut self, id: NodeId) -> Vec<Content> {
        self.node_mut(id)
            .map_or_else(Vec::new, |node| mem::take(&mut node.pending).into())
    }

    pub(crate) fn clear_pending(&mut self, id: NodeId) {
        if let Some(node) = self.node_mut(id) {
            node.pending.clear();
        }
    }

    pub(crate) fn push_result(&mut self, id: NodeId, output: Message) {
        if let Some(node) = self.node_mut(id) {
            node.result = Some(output);
        }
    }

    pub(crate) fn take_result(&mut self, id: NodeId) -> Option<Message> {
        self.node_mut(id)
            .and_then(|node| Some(node.result.take()))
            .unwrap_or_default()
    }

    pub(crate) fn clear_result(&mut self, id: NodeId) {
        if let Some(node) = self.node_mut(id) {
            node.result = None;
        }
    }
}
