pub mod event;
pub mod phase;
pub mod plan;
pub mod reduce;
use ai::{Content, Message, Role};
pub use phase::Phase;
use plan::Input;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::mem;
pub type NodeId = i64;
pub type JobId = i64;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Node {
    id: NodeId,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    phase: Phase,
    job: Option<JobId>,
    /// background node
    detached: bool,
    tool: Option<String>,
    call_id: Option<String>,
    call_params: Option<Value>,
    /// In-flight task list
    task_pending: Vec<Message>,
    /// Pending task list
    pending: Vec<Message>,
    contexts: Vec<Message>,
    result: Option<Message>,
    /// The child node result is only fetched once by the parent node.
    delivered: bool,
    error: Option<String>,
}

impl fmt::Display for Node {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "node #{} [{}] tool={} job={} parent={} detached={} children={} task_pending={} contexts={} pending={} result={} delivered={} error={} call_id={}",
            self.id,
            self.phase,
            self.tool.as_deref().unwrap_or("-"),
            self.job.unwrap_or(-1),
            self.parent.unwrap_or(-1),
            self.detached,
            self.children.len(),
            self.task_pending.len(),
            self.contexts.len(),
            self.pending.len(),
            self.result.is_some(),
            self.delivered,
            self.error.as_deref().unwrap_or("-"),
            self.call_id.as_deref().unwrap_or("-"),
        )
    }
}

impl Node {
    pub(crate) fn new(id: NodeId, parent: Option<NodeId>, phase: Phase) -> Self {
        Self {
            id,
            parent,
            phase,
            ..Self::default()
        }
    }

    pub fn id(&self) -> NodeId {
        self.id
    }

    pub fn parent(&self) -> Option<NodeId> {
        self.parent
    }

    pub fn children(&self) -> &[NodeId] {
        &self.children
    }

    pub fn tool(&self) -> Option<&str> {
        self.tool.as_deref()
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn job(&self) -> Option<JobId> {
        self.job
    }

    pub fn detached(&self) -> bool {
        self.detached
    }

    pub fn call_id(&self) -> Option<&str> {
        self.call_id.as_deref()
    }

    pub fn call_params(&self) -> Option<&Value> {
        self.call_params.as_ref()
    }

    pub fn task_pending(&self) -> &[Message] {
        &self.task_pending
    }

    pub fn contexts(&self) -> &[Message] {
        &self.contexts
    }

    pub fn pending(&self) -> &[Message] {
        &self.pending
    }

    pub fn result(&self) -> Option<&Message> {
        self.result.as_ref()
    }

    pub fn delivered(&self) -> bool {
        self.delivered
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn push_child(&mut self, child: NodeId) {
        self.children.push(child);
    }

    pub(crate) fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
    }

    pub(crate) fn set_job(&mut self, job: Option<JobId>) {
        self.job = job;
    }

    pub(crate) fn set_tool(&mut self, tool: Option<String>) {
        self.tool = tool;
    }

    pub(crate) fn set_detached(&mut self, detached: bool) {
        self.detached = detached;
    }

    pub(crate) fn set_call_id(&mut self, call_id: Option<String>) {
        self.call_id = call_id;
    }

    pub(crate) fn set_call_params(&mut self, call_params: Option<Value>) {
        self.call_params = call_params;
    }

    pub(crate) fn set_delivered(&mut self, delivered: bool) {
        self.delivered = delivered;
    }

    pub(crate) fn set_error(&mut self, error: Option<String>) {
        self.error = error;
    }

    pub(crate) fn push_task_pending(&mut self, message: Message) {
        self.task_pending.push(message);
    }

    pub(crate) fn take_task_pending(&mut self) -> Vec<Message> {
        mem::take(&mut self.task_pending)
    }

    pub(crate) fn replace_task_pending(&mut self, messages: Vec<Message>) {
        self.task_pending = messages;
    }

    pub(crate) fn push_context(&mut self, message: Message) {
        self.contexts.push(message);
    }

    pub(crate) fn push_pending(&mut self, input: Message) {
        self.pending.push(input);
    }

    pub(crate) fn take_pending(&mut self) -> Vec<Message> {
        let mut messages = mem::take(&mut self.pending);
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
        let request = self.call_params.take().is_some();

        if !self.delivered && self.parent.is_some() {
            self.set_result(if request {
                output
            } else if let Some(call_id) = &self.call_id {
                Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(call_id, output.to_text().into())],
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

    pub fn is_quiescent(&self) -> bool {
        self.nodes().all(|node| node.phase().is_terminal())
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
            for message in parent.contexts() {
                node.push_context(message.clone());
            }
        }
        match input {
            Some(Input::Args(params)) => node.set_call_params(Some(params)),
            Some(Input::Content(content)) if !content.is_empty() => {
                node.push_pending(Message::new(Role::User, content));
            }
            _ => (),
        }
        self.nodes.insert(node_id, node);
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
