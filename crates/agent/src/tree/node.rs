use super::{JobId, NodeId, Phase};
use crate::context::{Context, Contexts, ModelId};
use ai::{Content, Message};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::mem;
use std::sync::Arc;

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
    /// The model call may be carried by a tool_call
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
}

#[derive(Debug, Clone)]
pub enum Pending {
    Task(Message),
    Prompt(Message),
}

#[derive(Default, Clone)]
pub struct Node {
    id: NodeId,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    phase: Phase,
    job: Option<JobId>,
    spawn: Option<Spawn>,
    model: Option<ModelId>,
    /// Id of the last user message of the parent node
    fork_upto: Option<String>,
    pending: Vec<Pending>,
    contexts: Arc<Contexts>,
    /// First round started, the spawn record has been emitted
    started: bool,
    /// The structural record was written, the node can be rebuilt from the log
    restorable: bool,
    /// Id of the last user message of the current task
    anchor: Option<String>,
    delivered: bool,
}

impl fmt::Display for Node {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "node #{} [{}] tool={} job={} parent={} detached={} children={} contexts={} pending={} restorable={} call_id={}",
            self.id,
            self.phase,
            self.spawn().map(Spawn::tool).unwrap_or("-"),
            self.job.unwrap_or(-1),
            self.parent.unwrap_or(-1),
            self.spawn().is_some_and(Spawn::is_detached),
            self.children.len(),
            self.contexts.len(),
            self.pending.len(),
            self.restorable,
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
            restorable: true,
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

    pub fn model(&self) -> Option<&ModelId> {
        self.model.as_ref()
    }

    pub(crate) fn set_model(&mut self, model: ModelId) {
        self.model = Some(model);
    }

    pub fn spawn(&self) -> Option<&Spawn> {
        self.spawn.as_ref()
    }

    pub fn contexts(&self) -> &Contexts {
        &self.contexts
    }

    pub fn pending(&self) -> &[Pending] {
        &self.pending
    }

    pub fn anchor(&self) -> Option<&str> {
        self.anchor.as_deref()
    }

    pub fn restorable(&self) -> bool {
        self.restorable
    }

    pub(crate) fn started(&self) -> bool {
        self.started
    }

    pub(crate) fn mark_started(&mut self) {
        self.started = true;
    }

    pub(crate) fn mark_unrestorable(&mut self) {
        self.restorable = false;
    }

    pub(crate) fn set_anchor(&mut self, id: Option<String>) {
        self.anchor = id;
    }

    pub fn delivered(&self) -> bool {
        self.delivered
    }

    pub fn share_contexts(&self) -> Arc<Contexts> {
        Arc::clone(&self.contexts)
    }

    pub(crate) fn push_child(&mut self, child: NodeId) {
        self.children.push(child);
    }

    pub(crate) fn restore_child_order(&mut self) {
        // Node IDs follow creation order, but approval can delay a child's Spawn record
        self.children.sort_unstable();
    }

    pub(crate) fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
    }

    pub(crate) fn set_job(&mut self, job: Option<JobId>) {
        self.job = job;
    }

    pub(crate) fn set_tool(&mut self, tool: String) {
        match &mut self.spawn {
            Some(Spawn::ModelRun(run)) => {
                run.tool = tool;
            }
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

    pub(crate) fn set_delivered(&mut self, delivered: bool) {
        self.delivered = delivered;
    }

    pub(crate) fn contexts_mut(&mut self) -> &mut Contexts {
        Arc::make_mut(&mut self.contexts)
    }

    pub(crate) fn push_context(&mut self, context: Context) -> bool {
        if context.is_message()
            && context.parent_id.is_none()
            && context
                .message_data()
                .is_some_and(|data| data.role.is_user())
        {
            self.anchor = Some(context.id.clone());
        }
        self.contexts_mut().push(context)
    }

    pub(crate) fn extend_contexts(&mut self, contexts: impl IntoIterator<Item = Context>) {
        self.contexts_mut().extend(contexts);
    }

    pub(crate) fn push_pending(&mut self, context: Pending) {
        self.pending.push(context);
    }

    pub(crate) fn take_pending(&mut self) -> Vec<Pending> {
        mem::take(&mut self.pending)
    }

    pub(crate) fn spawn_mut(&mut self) -> Option<&mut Spawn> {
        self.spawn.as_mut()
    }
}
