use crate::context::{Context, Contexts};
use ai::{Content, Message, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::mem;
use std::sync::Arc;

use super::JobId;
use super::NodeId;
use super::Phase;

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
    /// In-flight task list.
    ///
    /// after task finished, all contents are moved to `contexts`.
    task_pending: Vec<Context>,
    /// Pending task list
    ///
    /// when starting a task, all contents are moved to `task_pending`
    pending: Vec<Context>,
    /// 与在途请求共享, 写入时复制
    contexts: Arc<Contexts>,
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

    pub fn task_pending(&self) -> &[Context] {
        &self.task_pending
    }

    pub fn contexts(&self) -> &Contexts {
        &self.contexts
    }

    pub(crate) fn share_contexts(&self) -> Arc<Contexts> {
        Arc::clone(&self.contexts)
    }

    pub fn pending(&self) -> &[Context] {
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

    pub(crate) fn push_task_pending(&mut self, context: Context) {
        self.task_pending.push(context);
    }

    pub(crate) fn replace_task_pending(&mut self, contexts: Vec<Context>) {
        self.task_pending = contexts;
    }

    pub(crate) fn archive_task_pending(&mut self) {
        let task_pending = mem::take(&mut self.task_pending);
        Arc::make_mut(&mut self.contexts).extend(task_pending);
    }

    pub(crate) fn replace_contexts(&mut self, contexts: Arc<Contexts>) {
        self.contexts = contexts
    }

    pub(crate) fn push_context(&mut self, context: Context) {
        Arc::make_mut(&mut self.contexts).push(context);
    }

    pub(crate) fn push_pending(&mut self, context: Context) {
        self.pending.push(context);
    }

    pub(crate) fn take_pending(&mut self) -> Vec<Context> {
        mem::take(&mut self.pending)
    }

    pub(crate) fn has_input(&self) -> bool {
        self.call_params.is_some() || self.task_pending.iter().any(Context::is_message)
    }

    pub(crate) fn set_result(&mut self, output: Message) {
        self.result = Some(output);
    }

    /// 最近一次完成时归档的输出
    /// todo 语义已经变了,contexts现在是日志事实,而不是llm上下文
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

    pub(crate) fn finish_job(&mut self, output: Message, error: Option<String>) {
        self.archive_task_pending();
        self.push_context(Context::message(output.clone()));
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
        self.job = None;
        self.error = error;
    }
}
