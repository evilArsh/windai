use super::{JobId, NodeId, Phase};
use crate::context::{Context, Contexts, Kind, StopReason, TurnId};
use crate::tools::CallOptions;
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
        #[serde(skip)]
        input: Vec<Content>,
    },
    #[serde(rename = "tool_call")]
    Tool {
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

    pub(crate) fn routing(&self) -> Self {
        let target = match &self.target {
            SpawnTarget::Model { call_id, .. } => SpawnTarget::Model {
                call_id: call_id.clone(),
                input: Vec::new(),
            },
            SpawnTarget::Tool { call_id, .. } => SpawnTarget::Tool {
                call_id: call_id.clone(),
                params: None,
            },
        };
        Self {
            tool: self.tool.clone(),
            options: self.options,
            target,
        }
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

#[derive(Clone)]
pub struct Node {
    id: NodeId,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    phase: Phase,
    job: Option<JobId>,
    spawn: Option<Spawn>,
    created_at: i64,
    turn_id: TurnId,
    by_turn: Option<TurnId>,
    waiting: Vec<NodeId>,
    pending: Vec<Pending>,
    contexts: Arc<Contexts>,
    /// First round started, the spawn record has been emitted
    started: bool,
    delivered: bool,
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
        phase: Phase,
        created_at: i64,
        turn_id: TurnId,
        by_turn: Option<TurnId>,
        spawn: Option<Spawn>,
    ) -> Self {
        Self {
            id,
            parent,
            phase,
            created_at,
            turn_id,
            by_turn,
            spawn,
            children: Vec::new(),
            waiting: Vec::new(),
            job: None,
            pending: Vec::new(),
            contexts: Arc::default(),
            started: false,
            delivered: false,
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

    pub fn turn_id(&self) -> &TurnId {
        &self.turn_id
    }

    pub fn by_turn(&self) -> Option<&TurnId> {
        self.by_turn.as_ref()
    }

    pub fn current_turn(&self) -> &[Context] {
        self.contexts.turn(&self.turn_id)
    }

    pub fn turn_output(&self) -> Option<&Context> {
        self.contexts.last_message().filter(|entry| {
            entry.node == self.id && entry.turn_id == self.turn_id && entry.is_terminal_reply()
        })
    }

    pub fn latest_model_reply(&self) -> Option<&Context> {
        self.contexts
            .latest_model_reply()
            .filter(|entry| entry.node == self.id)
    }

    pub fn waiting_children(&self) -> &[NodeId] {
        &self.waiting
    }

    pub(super) fn wait_for(&mut self, id: NodeId) {
        self.waiting.push(id);
    }

    pub(super) fn child_finished(&mut self, id: NodeId) {
        self.waiting.retain(|&child| child != id);
    }

    pub(super) fn begin_turn(&mut self) {
        self.turn_id = TurnId::generate();
        self.by_turn = None;
    }

    pub(super) fn context(&self, data: Kind) -> Context {
        let mut context = Context::new(self.id, self.turn_id.clone(), data);
        context.by_turn = self.by_turn.clone();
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

    pub(crate) fn started(&self) -> bool {
        self.started
    }

    pub(crate) fn mark_started(&mut self) {
        self.started = true;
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
        if phase.is_terminal()
            && let Some(spawn) = &mut self.spawn
        {
            match &mut spawn.target {
                SpawnTarget::Model { input, .. } => *input = Vec::new(),
                SpawnTarget::Tool { params, .. } => *params = None,
            }
        }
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

    pub(super) fn discard_inheritance(&mut self) {
        if let Some(spawn) = &mut self.spawn {
            spawn.options.fork = false;
        }
        self.contexts = Arc::default();
    }

    pub(crate) fn set_delivered(&mut self, delivered: bool) {
        self.delivered = delivered;
    }

    pub(crate) fn contexts_mut(&mut self) -> &mut Contexts {
        Arc::make_mut(&mut self.contexts)
    }

    pub(crate) fn backfill(&mut self) {
        Arc::make_mut(&mut self.contexts).backfill(&self.turn_id);
    }

    pub(crate) fn restore_context(&mut self, context: Context) {
        match &context.data {
            Kind::Prompt { .. } => {}
            Kind::Message { data, .. } if data.role.is_user() => {
                let same_turn = context.turn_id == self.turn_id;
                let origin = if same_turn { self.by_turn() } else { None };
                if self.spawn().is_some_and(Spawn::is_call)
                    || context.by_turn.as_ref() != origin
                    || !self.contexts.turn(&context.turn_id).is_empty()
                {
                    return;
                }
                if !same_turn {
                    self.backfill();
                    self.turn_id = context.turn_id.clone();
                    self.by_turn = None;
                }
            }
            Kind::Message {
                data,
                updates: None,
                ..
            } if data.role.is_assistant() || data.role.is_tool() => {
                if context.turn_id != self.turn_id
                    || context.by_turn != self.by_turn
                    || self.turn_output().is_some()
                    || (self.current_turn().is_empty() && !self.can_finish_without_input(&context))
                {
                    return;
                }
                if data.role.is_assistant() {
                    self.backfill();
                }
            }
            _ => return,
        }
        self.contexts_mut().push(context);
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
            .and_then(|turn| parent.contexts().before_turn(parent.id(), turn))
        else {
            log::warn!("[tree] missing fork boundary for node {}", self.id);
            return;
        };
        self.contexts_mut().extend(prefix.iter().cloned());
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
