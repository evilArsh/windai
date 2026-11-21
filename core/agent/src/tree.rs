pub mod event;
pub mod phase;
pub mod reduce;
use crate::jobs::llm::messages_of;
pub use phase::Phase;
use std::collections::BTreeMap;
use std::mem;
use wind_ai::{Content, Message};
pub type NodeId = i64;
pub type JobId = i64;

pub struct Node {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub route: Option<String>,
    pub phase: Phase,
    pub job: Option<JobId>,
    /// 后台节点
    pub detached: bool,

    /// LLM 请求上下文
    pub contexts: Vec<Message>,
    /// 待消费列表
    pub pending: Vec<Message>,
    /// 请求结果
    pub result: Option<Message>,
}
impl Node {
    pub(crate) fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
    }

    pub(crate) fn set_job(&mut self, job: Option<JobId>) {
        self.job = job;
    }

    pub(crate) fn push_context(&mut self, message: Message) {
        self.contexts.push(message);
    }

    pub(crate) fn push_pending(&mut self, input: Message) {
        self.pending.push(input);
    }

    pub(crate) fn take_pending(&mut self) -> Vec<Message> {
        mem::take(&mut self.pending)
    }

    pub(crate) fn push_result(&mut self, output: Message) {
        self.result = Some(output);
    }

    pub(crate) fn take_result(&mut self) -> Option<Message> {
        self.result.take()
    }

    pub(crate) fn accepts_report(&self, job: JobId) -> bool {
        self.job == Some(job) && self.phase.accepts_job_report()
    }
}

pub struct Tree {
    nodes: BTreeMap<NodeId, Node>,
    root: Option<NodeId>,
    node_seq: NodeId,
    job_seq: JobId,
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

    /// 后台节点以外的全部同步子节点
    pub fn barrier_children(&self, id: NodeId) -> Vec<NodeId> {
        let Some(node) = self.node(id) else {
            return Vec::new();
        };
        node.children
            .iter()
            .copied()
            .filter(|child| self.node(*child).is_none_or(|node| !node.detached))
            .collect()
    }

    pub fn all_children_terminal(&self, id: NodeId) -> bool {
        let Some(node) = self.node(id) else {
            return true;
        };
        self.children_all_terminal(&node.children)
    }

    fn children_all_terminal(&self, children: &[NodeId]) -> bool {
        children.iter().all(|child| {
            self.node(*child)
                .is_none_or(|node| node.detached || node.phase.is_terminal())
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
        route: Option<String>,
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
        let job = self.next_job_id();
        self.nodes.insert(
            node_id,
            Node {
                id: node_id,
                parent,
                route,
                children: Vec::new(),
                phase,
                job: Some(job),
                detached,
                pending: pending.map(messages_of).unwrap_or_default(),
                contexts: contexts.unwrap_or_default(),
                result: None,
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
        pending: Option<Vec<Message>>,
        result: Option<Message>,
    ) {
        self.nodes.insert(
            id,
            Node {
                id,
                parent,
                children,
                route: router_name,
                phase,
                job: None,
                detached,
                pending: pending.unwrap_or_default(),
                contexts: contexts.unwrap_or_default(),
                result,
            },
        );
        if parent.is_none() && self.root.is_none() {
            self.root = Some(id);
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
}
