use super::{JobId, NodeId, Phase};
use crate::context::{Context, Contexts, ModelId, ModelRun, StopReason};
use crate::tools::CallOptions;
use ai::{Content, Message, Usage};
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
pub struct Spawn {
    pub tool: String,
    pub options: CallOptions,
    #[serde(flatten)]
    pub target: SpawnTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum SpawnTarget {
    #[serde(rename = "model_run")]
    Model {
        call_id: Option<String>,
        input: Vec<Content>,
    },
    #[serde(rename = "tool_call")]
    Tool {
        call_id: String,
        #[serde(rename = "call_params")]
        params: Option<Value>,
    },
}

impl Spawn {
    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn call_id(&self) -> Option<&str> {
        match &self.target {
            SpawnTarget::Model { call_id, .. } => call_id.as_deref(),
            SpawnTarget::Tool { call_id, .. } => Some(call_id),
        }
    }

    pub fn is_call(&self) -> bool {
        matches!(self.target, SpawnTarget::Tool { .. })
    }

    pub fn is_detached(&self) -> bool {
        self.options.mode.is_background()
    }

    pub fn take_model_content(&mut self) -> Option<Vec<Content>> {
        match &mut self.target {
            SpawnTarget::Model { input, .. } => Some(mem::take(input)),
            SpawnTarget::Tool { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Pending {
    Task(Message),
    Prompt(Message),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Succeeded,
    Failed,
    Denied,
    Cancelled,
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
    pub(crate) active_model: Option<ModelRun>,
    pub(super) active_usage: Option<Usage>,
    pub(crate) started_at_ms: i64,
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
            started_at_ms: chrono::Utc::now().timestamp_millis(),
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

    pub fn outcome(&self) -> Option<Outcome> {
        match self.phase {
            Phase::Aborted => Some(Outcome::Cancelled),
            Phase::Done => match self.contexts.last_message()?.1 {
                StopReason::End => Some(Outcome::Succeeded),
                StopReason::Failed => Some(Outcome::Failed),
                StopReason::Denied => Some(Outcome::Denied),
                StopReason::Aborted => Some(Outcome::Cancelled),
            },
            _ => None,
        }
    }

    pub fn started_at_ms(&self) -> i64 {
        self.started_at_ms
    }

    fn last_own_message(&self) -> Option<&Context> {
        self.contexts
            .entries()
            .iter()
            .rev()
            .find(|entry| entry.node == self.id && entry.is_message())
    }

    pub fn finished_at_ms(&self) -> Option<i64> {
        self.phase.is_terminal().then(|| {
            self.last_own_message()
                .map_or(self.started_at_ms, |entry| entry.at)
        })
    }

    pub fn result(&self) -> Option<&Message> {
        self.phase.is_terminal().then_some(())?;
        self.last_own_message()?
            .message_data()
            .filter(|message| message.role.is_assistant())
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
            Some(spawn) if !spawn.is_call() => spawn.tool = tool,
            Some(_) => (),
            None => {
                self.spawn = Some(Spawn {
                    tool,
                    options: CallOptions::default(),
                    target: SpawnTarget::Model {
                        call_id: None,
                        input: Vec::new(),
                    },
                })
            }
        }
    }

    pub(crate) fn set_spawn(&mut self, spawn: Option<Spawn>) {
        self.spawn = spawn;
    }

    pub(crate) fn discard_initial_input(&mut self) {
        if let Some(spawn) = &mut self.spawn {
            spawn.take_model_content();
        }
        self.fork_upto = None;
        self.contexts = Arc::default();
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
            if self.parent.is_none() || self.last_own_message().is_some() {
                self.started_at_ms = context.at;
            }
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
