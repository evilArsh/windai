use crate::context::{Context, Contexts};
use ai::Content;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use std::fmt;
use std::mem;
use std::sync::Arc;

use super::JobId;
use super::NodeId;
use super::Phase;

#[derive(Debug, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
}

#[derive(Debug)]
pub enum Step {
    Spawn(Spawn),
    Deny { call_id: String, reason: String },
}

impl Step {
    pub fn call_id(&self) -> Option<&str> {
        match self {
            Self::Spawn(spawn) => spawn.call_id(),
            Self::Deny { call_id, .. } => Some(call_id),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Spawn {
    ModelRun(ModelRun),
    ToolCall(ToolCall),
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ModelRun {
    pub tool: String,
    /// 模型调用能力可能以 tool_call 的方式承载
    pub call_id: Option<String>,
    pub input: Vec<Content>,
    pub fork: bool,
    pub detached: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub tool: String,
    pub call_id: String,
    pub call_params: Option<Value>,
    pub fork: bool,
    pub detached: bool,
    pub suspended: bool,
}

impl Spawn {
    pub fn tool(&self) -> &str {
        match self {
            Self::ModelRun(run) => &run.tool,
            Self::ToolCall(call) => &call.tool,
        }
    }

    pub fn call_id(&self) -> Option<&str> {
        match self {
            Self::ModelRun(run) => run.call_id.as_deref(),
            Self::ToolCall(call) => Some(&call.call_id),
        }
    }

    pub fn is_call(&self) -> bool {
        matches!(self, Self::ToolCall(_))
    }

    pub fn is_suspended(&self) -> bool {
        match self {
            Self::ModelRun(_) => false,
            Self::ToolCall(call) => call.suspended,
        }
    }

    pub fn is_detached(&self) -> bool {
        match self {
            Self::ModelRun(run) => run.detached,
            Self::ToolCall(call) => call.detached,
        }
    }

    pub fn need_fork(&self) -> bool {
        match self {
            Self::ModelRun(run) => run.fork,
            Self::ToolCall(call) => call.fork,
        }
    }

    pub fn take_model_content(&mut self) -> Option<Vec<Content>> {
        match self {
            Self::ModelRun(run) => Some(mem::take(&mut run.input)),
            Self::ToolCall(_) => None,
        }
    }

    pub fn take_call_args(&mut self) -> Option<Value> {
        match self {
            Self::ToolCall(call) => call.call_params.take(),
            Self::ModelRun(_) => None,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Node {
    id: NodeId,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    phase: Phase,
    job: Option<JobId>,
    spawn: Option<Spawn>,
    /// 父节点最后一条 user 消息的 id
    fork_upto: Option<String>,
    pending: Vec<Context>,
    contexts: Arc<Contexts>,
    logged: Option<bool>,
    delivered: bool,
}

impl fmt::Display for Node {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "node #{} [{}] tool={} job={} parent={} detached={} children={} contexts={} pending={} logged={} call_id={}",
            self.id,
            self.phase,
            self.spawn().map(Spawn::tool).unwrap_or("-"),
            self.job.unwrap_or(-1),
            self.parent.unwrap_or(-1),
            self.spawn().is_some_and(Spawn::is_detached),
            self.children.len(),
            self.contexts.len(),
            self.pending.len(),
            match self.logged {
                None => "pending",
                Some(true) => "yes",
                Some(false) => "no",
            },
            self.spawn().and_then(Spawn::call_id).unwrap_or("-"),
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

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn job(&self) -> Option<JobId> {
        self.job
    }

    pub fn spawn(&self) -> Option<&Spawn> {
        self.spawn.as_ref()
    }

    pub fn contexts(&self) -> &Contexts {
        &self.contexts
    }

    pub fn pending(&self) -> &[Context] {
        &self.pending
    }

    pub fn logged(&self) -> Option<bool> {
        self.logged
    }

    pub fn delivered(&self) -> bool {
        self.delivered
    }

    pub(crate) fn share_contexts(&self) -> Arc<Contexts> {
        Arc::clone(&self.contexts)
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

    pub(crate) fn set_tool(&mut self, tool: String) {
        match &mut self.spawn {
            Some(Spawn::ModelRun(run)) => run.tool = tool,
            Some(Spawn::ToolCall(_)) => (),
            None => {
                self.spawn = Some(Spawn::ModelRun(ModelRun {
                    tool,
                    ..ModelRun::default()
                }))
            }
        }
    }

    pub(crate) fn set_spawn(&mut self, spawn: Option<Spawn>) {
        self.spawn = spawn;
    }

    pub(crate) fn set_fork_upto(&mut self, upto: Option<String>) {
        self.fork_upto = upto;
    }

    pub(crate) fn take_fork_upto(&mut self) -> Option<String> {
        self.fork_upto.take()
    }

    pub(crate) fn set_logged(&mut self, logged: Option<bool>) {
        self.logged = logged;
    }

    pub(crate) fn set_delivered(&mut self, delivered: bool) {
        self.delivered = delivered;
    }

    pub(crate) fn push_context(&mut self, context: Context) {
        Arc::make_mut(&mut self.contexts).push(context);
    }

    pub(crate) fn extend_contexts(&mut self, contexts: impl IntoIterator<Item = Context>) {
        Arc::make_mut(&mut self.contexts).extend(contexts);
    }

    pub(crate) fn push_pending(&mut self, context: Context) {
        self.pending.push(context);
    }

    pub(crate) fn take_pending(&mut self) -> Vec<Context> {
        mem::take(&mut self.pending)
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending.clear();
    }

    pub(crate) fn spawn_mut(&mut self) -> Option<&mut Spawn> {
        self.spawn.as_mut()
    }
}
