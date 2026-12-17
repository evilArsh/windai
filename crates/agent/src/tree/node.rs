use super::{JobId, NodeId, Phase};
use crate::context::{Context, Contexts, Kind, StopReason, TurnId};
use crate::tools::CallOptions;
use ai::{Content, Message};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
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
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpawnTarget {
    ModelRun {
        call_id: Option<String>,
        #[serde(skip)]
        input: Vec<Content>,
    },
    ToolCall {
        call_id: String,
        #[serde(skip)]
        params: Option<Value>,
    },
}

impl Spawn {
    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn call_id(&self) -> Option<&str> {
        match &self.target {
            SpawnTarget::ModelRun { call_id, .. } => call_id.as_deref(),
            SpawnTarget::ToolCall { call_id, .. } => Some(call_id),
        }
    }

    pub fn is_call(&self) -> bool {
        matches!(self.target, SpawnTarget::ToolCall { .. })
    }

    pub fn is_detached(&self) -> bool {
        self.options.mode.is_background()
    }

    pub fn take_model_content(&mut self) -> Option<Vec<Content>> {
        match &mut self.target {
            SpawnTarget::ModelRun { input, .. } => Some(mem::take(input)),
            SpawnTarget::ToolCall { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Pending {
    Task(Message, Option<Map<String, Value>>),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    id: TurnId,
    by: Option<TurnId>,
}

impl Turn {
    pub(crate) fn new(id: TurnId, by: Option<TurnId>) -> Self {
        Self { id, by }
    }

    pub(super) fn generate(by: Option<TurnId>) -> Self {
        Self::new(TurnId::generate(), by)
    }

    pub fn id(&self) -> &TurnId {
        &self.id
    }

    pub fn by(&self) -> Option<&TurnId> {
        self.by.as_ref()
    }
}

#[derive(Clone)]
pub struct Node {
    id: NodeId,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    phase: Phase,
    job: Option<JobId>,
    spawn: Option<Spawn>,
    created_at: i64,
    turn: Turn,
    pending: Vec<Pending>,
    contexts: Arc<Contexts>,
}

impl fmt::Display for Node {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "node #{} [{}] tool={} job={} parent={} detached={} children={} contexts={} pending={} call_id={}",
            self.id,
            self.phase,
            self.spawn().map(Spawn::tool).unwrap_or("-"),
            self.job().unwrap_or(-1),
            self.parent.unwrap_or(-1),
            self.spawn().is_some_and(Spawn::is_detached),
            self.children.len(),
            self.contexts.len(),
            self.pending.len(),
            self.spawn().and_then(Spawn::call_id).unwrap_or("-"),
        )
    }
}

impl Node {
    pub(crate) fn new(
        id: NodeId,
        parent: Option<NodeId>,
        created_at: i64,
        turn: Turn,
        spawn: Option<Spawn>,
    ) -> Self {
        Self {
            id,
            parent,
            phase: Phase::Idle,
            created_at,
            turn,
            spawn,
            children: Vec::new(),
            job: None,
            pending: Vec::new(),
            contexts: Arc::default(),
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
            Phase::Done => match self.turn_output()?.stop_reason()? {
                StopReason::End => Some(Outcome::Succeeded),
                StopReason::ToolCalls => None,
                StopReason::Failed => Some(Outcome::Failed),
                StopReason::Denied => Some(Outcome::Denied),
                StopReason::Aborted => Some(Outcome::Cancelled),
            },
            _ => None,
        }
    }

    pub fn created_at(&self) -> i64 {
        self.created_at
    }

    pub fn turn(&self) -> &Turn {
        &self.turn
    }

    pub fn turn_id(&self) -> &TurnId {
        self.turn.id()
    }

    pub fn by_turn(&self) -> Option<&TurnId> {
        self.turn.by()
    }

    pub fn current_turn(&self) -> &[Context] {
        self.contexts.turn(self.turn_id())
    }

    pub(super) fn last_in_turn(&self) -> Option<&Context> {
        self.contexts
            .last_message()
            .filter(|entry| entry.node == self.id && &entry.turn_id == self.turn_id())
    }

    pub fn turn_output(&self) -> Option<&Context> {
        self.last_in_turn()
            .filter(|entry| entry.is_terminal_reply())
    }

    pub fn latest_model_reply(&self) -> Option<&Context> {
        self.contexts
            .latest_model_reply()
            .filter(|entry| entry.node == self.id)
    }

    pub(super) fn begin_turn(&mut self) {
        self.turn = Turn::generate(None);
    }

    pub(super) fn context(&self, data: Kind) -> Context {
        let mut context = Context::new(self.id, self.turn_id().clone(), data);
        context.by_turn = self.by_turn().cloned();
        if matches!(context.data, Kind::Spawn { .. }) {
            context.at = self.created_at;
        }
        context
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

    pub fn pending(&self) -> &[Pending] {
        &self.pending
    }

    pub(super) fn has_tasks(&self) -> bool {
        self.pending
            .iter()
            .any(|item| matches!(item, Pending::Task(..)))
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
        if !phase.is_running() {
            self.job = None;
        }
        if !phase.is_terminal() {
            return;
        }
        if let Some(spawn) = &mut self.spawn {
            match &mut spawn.target {
                SpawnTarget::ModelRun { input, .. } => *input = Vec::new(),
                SpawnTarget::ToolCall { params, .. } => *params = None,
            }
        }
    }

    pub(super) fn set_job(&mut self, job: JobId) {
        self.job = Some(job);
    }

    pub(crate) fn set_tool(&mut self, tool: String) {
        match &mut self.spawn {
            Some(spawn) if !spawn.is_call() => spawn.tool = tool,
            Some(_) => (),
            None => {
                self.spawn = Some(Spawn {
                    tool,
                    options: CallOptions::default(),
                    target: SpawnTarget::ModelRun {
                        call_id: None,
                        input: Vec::new(),
                    },
                })
            }
        }
    }

    pub(super) fn discard_inheritance(&mut self) {
        if let Some(spawn) = &mut self.spawn {
            spawn.options.fork = false;
        }
        self.contexts = Arc::default();
    }

    pub(crate) fn contexts_mut(&mut self) -> &mut Contexts {
        Arc::make_mut(&mut self.contexts)
    }

    pub(crate) fn restore_context(&mut self, context: Context) {
        let mut next_turn = None;
        if let Kind::Message { data, .. } = &context.data {
            if data.role.is_user() {
                let same_turn = &context.turn_id == self.turn_id();
                let origin = if same_turn { self.by_turn() } else { None };
                if self.spawn().is_some_and(Spawn::is_call) || context.by_turn.as_ref() != origin {
                    return;
                }
                if !same_turn {
                    next_turn = Some(Turn::new(context.turn_id.clone(), None));
                }
            } else {
                if !(data.role.is_assistant() || data.role.is_tool())
                    || &context.turn_id != self.turn_id()
                    || context.by_turn.as_ref() != self.by_turn()
                {
                    return;
                }
                match self.last_in_turn() {
                    Some(last) if last.is_terminal_reply() => return,
                    None if !self.can_finish_without_input(&context) => return,
                    _ => {}
                }
            }
        }
        if self.contexts_mut().insert(context, true)
            && let Some(turn) = next_turn
        {
            self.turn = turn;
        }
    }

    fn can_finish_without_input(&self, context: &Context) -> bool {
        let Some(spawn) = self.spawn() else {
            return false;
        };
        context.is_terminal_reply()
            && (spawn.is_call()
                || (spawn.options.approval
                    && matches!(
                        context.stop_reason(),
                        Some(StopReason::Denied | StopReason::Aborted | StopReason::Failed)
                    )))
    }

    pub(crate) fn inherit(&mut self, parent: &Node) {
        if !self.spawn().is_some_and(|spawn| spawn.options.fork) {
            return;
        }
        let Some(prefix) = self
            .by_turn()
            .and_then(|turn| parent.contexts().fork(parent.id(), turn))
        else {
            log::warn!("[tree] missing fork boundary for node {}", self.id);
            return;
        };
        self.contexts = Arc::new(prefix);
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
