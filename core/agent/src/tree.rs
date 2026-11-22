pub mod event;
pub mod phase;
pub mod reduce;
use crate::jobs::llm::messages_of;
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
    /// LLM 请求上下文
    pub contexts: Vec<Message>,
    /// 待消费列表
    pub pending: Vec<Message>,
    /// 请求结果
    pub result: Option<Message>,
    pub error: Option<String>,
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
            messages.push(Message::new(Role::User, users).to_text_content(Role::User));
        }
        messages
    }

    pub(crate) fn set_result(&mut self, output: Message) {
        self.result = Some(output);
    }

    pub(crate) fn take_result(&mut self) -> Option<Message> {
        self.result.take()
    }
}

/// Agent 实例树
///
/// 规则
///
/// 1. ToolCallRes 和正常响应结果放入 result
/// 2. ToolCallReq 放入 pending 列表
/// 3. 节点 Resume 的逻辑:
/// 取出所有终态子节点结果放入 pending 列表,
/// 合并所有 pending 数据并排序, 开始任务前放入节点的 contexts: 非LLM请求不需要上下文, 仅作为回放
/// ~~4. Abort. 终止一个节点, 不清空 pending 和 result, 但是 resume 时不取数据~~
/// ~~5. 向一个已经 Aborted 的节点投递任务并开始前,清空 pending?~~
/// 6. Restore节点时. 1. 若 pending 中存在 ToolCallReq, 子节点此时必存在被异常终止的一次请求, 可恢复
///
/// ! 我的决定: 终止一个任务, 将所有 pending 和 子结果 result 搜集, 放入上下文,
/// llm abort
/// tool_call abort
/// ocr一次性http abort
///
/// 现在问题: abort 的行为要固定
/// 终止任务后, job是否直接停止而不是向上发Aborted, 由树自己处理
///
/// 终止分为正常终止和异常终止,异常终止由Restore处理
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
        self.all_terminal(&node.children)
    }

    fn all_terminal(&self, children: &[NodeId]) -> bool {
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
        task_id: Option<String>,
        route: Option<String>,
        pending: Option<Vec<Content>>,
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
                phase,
                task_id,
                parent,
                route,
                children: Vec::new(),
                job: Some(job),
                detached,
                pending: pending.map(messages_of).unwrap_or_default(),
                contexts: vec![],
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

    pub(crate) fn restore_node(&mut self, node: Node) {
        let Node { id, parent, .. } = node;
        self.nodes.insert(id, node);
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

fn has_tool_result(message: &Message) -> bool {
    message.role == Role::Tool
        && message
            .content
            .iter()
            .all(|content| matches!(content, Content::ToolCallRes { .. }))
}

fn has_tool_calls(message: &Message) -> bool {
    message
        .content
        .iter()
        .all(|content| matches!(content, Content::ToolCallReq { .. }))
}

/// 待消费顺序: ToolCallReq, ToolCallRes, 其它, Role::User
fn pending_rank(message: &Message) -> u8 {
    if has_tool_calls(message) {
        0
    } else if has_tool_result(message) {
        1
    } else if message.role == Role::User {
        3
    } else {
        2
    }
}
