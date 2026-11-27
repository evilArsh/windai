pub mod event;
pub mod phase;
pub mod reduce;
use crate::tool::stored_request;
pub use phase::Phase;
use std::collections::BTreeMap;
use std::mem;
use wind_ai::{Content, Message, Role};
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

    /// 父节点分配的id, 用于配对父任务和结果, 父节点可同时分配多个子任务
    ///
    /// tool_call_id ∈ task_id
    pub task_id: Option<String>,
    /// 在途消费列表
    pub task_pending: Vec<Message>,
    /// LLM 请求上下文
    pub contexts: Vec<Message>,
    /// 待消费列表
    pub pending: Vec<Message>,
    /// 请求结果
    pub result: Option<Message>,
    /// 子节点结果只会被父节点取一次
    pub delivered: bool,
    pub error: Option<String>,
}
impl Node {
    pub(crate) fn is_tool_child(&self) -> bool {
        let (Some(id), Some(route)) = (&self.task_id, &self.route) else {
            return false;
        };
        let matches_input = |input: &[Message]| matches!(stored_request(input), Some((call_id, name, _)) if call_id == id && name == route);
        matches_input(&self.task_pending)
            || (self.phase.is_terminal()
                && matches!(self.contexts.as_slice(), [.., input, _] if matches_input(std::slice::from_ref(input))))
    }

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
        let mut messages = mem::take(&mut self.pending);
        messages.sort_by_key(pending_rank);
        // Role::User 合并为一条, 排在最后
        let mut users = Vec::new();
        messages.retain_mut(|message| {
            if message.role == Role::User {
                users.append(&mut message.content);
                false
            } else {
                true
            }
        });
        if !users.is_empty() {
            messages.push(Message::new(Role::User, users));
        }
        messages
    }

    pub(crate) fn set_result(&mut self, output: Message) {
        self.result = Some(output);
    }

    /// 最近一次完成时归档的输出
    pub fn output(&self) -> Option<&Message> {
        if self.phase.is_terminal() {
            self.contexts.last()
        } else {
            None
        }
    }

    pub(crate) fn take_result(&mut self) -> Option<Message> {
        if self.delivered {
            return None;
        }
        let result = self.result.take()?;
        self.delivered = true;
        Some(result)
    }

    pub(crate) fn finish_job(&mut self, output: Message, phase: Phase, error: Option<String>) {
        self.contexts.append(&mut self.task_pending);
        self.push_context(output.clone());
        
        if !self.delivered && self.parent.is_some() {
            self.set_result(if is_tool_result(&output) {
                output
            } else if let Some(task_id) = &self.task_id {
                Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(task_id, output.to_text().into())],
                )
            } else {
                output
            });
        }
        self.phase = phase;
        self.job = None;
        self.error = error;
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
        self.nodes().all(|node| {
            node.phase.is_terminal()
                && node.pending.is_empty()
                && node.task_pending.is_empty()
                && node.result.is_none()
        })
    }

    /// 后台节点以外的全部同步子节点
    pub fn barrier_children(&self, id: NodeId) -> Vec<NodeId> {
        let Some(node) = self.node(id) else {
            return Vec::new();
        };
        node.children
            .iter()
            .copied()
            .filter(|child| {
                self.node(*child)
                    .is_none_or(|node| !node.detached && !node.delivered)
            })
            .collect()
    }

    pub fn all_children_terminal(&self, id: NodeId) -> bool {
        let Some(node) = self.node(id) else {
            return true;
        };
        self.all_terminal(&node.children)
    }

    fn all_terminal(&self, children: &[NodeId]) -> bool {
        children.iter().all(|child| {
            self.node(*child)
                .is_none_or(|node| node.detached || node.delivered || node.phase.is_terminal())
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
        task_id: Option<String>,
        route: Option<String>,
        pending: Option<Vec<Content>>,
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
        let contexts = match parent {
            Some(parent_id) if fork => self
                .node(parent_id)
                .map(|node| node.contexts.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        self.nodes.insert(
            node_id,
            Node {
                id: node_id,
                phase,
                task_id,
                parent,
                route,
                children: Vec::new(),
                job: None,
                detached,
                task_pending: vec![],
                pending: pending.map(messages_of).unwrap_or_default(),
                contexts,
                result: None,
                delivered: parent.is_none(),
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

    pub(crate) fn restore(&mut self, nodes: Vec<Node>) {
        self.nodes.clear();
        self.root = None;
        self.node_seq = 0;
        self.job_seq = 0;
        for mut node in nodes {
            let Node { id, parent, .. } = node;
            self.node_seq = self.node_seq.max(id);
            self.job_seq = self.job_seq.max(node.job.unwrap_or_default());
            node.job = None;
            if node.phase.is_suspended() || node.is_tool_child() {
                node.pending.clear();
            }
            self.nodes.insert(id, node);
            if parent.is_none() && self.root.is_none() {
                self.root = Some(id);
            }
        }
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

fn is_tool_result(message: &Message) -> bool {
    message.role == Role::Tool
        && !message.content.is_empty()
        && message
            .content
            .iter()
            .all(|content| matches!(content, Content::ToolCallRes { .. }))
}

fn messages_of(input: Vec<Content>) -> Vec<Message> {
    let (results, rest): (Vec<_>, _) = input
        .into_iter()
        .partition(|content| matches!(content, Content::ToolCallRes { .. }));
    [(Role::Tool, results), (Role::User, rest)]
        .into_iter()
        .filter_map(|(role, content)| (!content.is_empty()).then(|| Message::new(role, content)))
        .collect()
}

/// 拥有 ToolCallReq
///
/// 推理的响应 [Reasoning, ToolCallReq, ToolCallReq]
fn has_tool_calls(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|content| matches!(content, Content::ToolCallReq { .. }))
}

/// 待消费顺序: ToolCallReq, ToolCallRes, 其它, Role::User
fn pending_rank(message: &Message) -> u8 {
    if has_tool_calls(message) {
        0
    } else if is_tool_result(message) {
        1
    } else if message.role == Role::User {
        3
    } else {
        2
    }
}
