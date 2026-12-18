use super::{JobId, NodeId, Phase};
use crate::context::{Context, Contexts, Kind, StopReason, TurnId};
use crate::tools::CallOptions;
use ai::{Content, Message, Role};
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

/// A planned call, including its initial input.
#[derive(Debug, Clone)]
pub struct Spawn {
    pub tool: String,
    pub options: CallOptions,
    pub target: SpawnTarget,
}

#[derive(Debug, Clone)]
pub enum SpawnTarget {
    ModelRun {
        call_id: Option<String>,
        input: Vec<Content>,
    },
    ToolCall {
        call_id: String,
        params: Value,
    },
}

/// Routing metadata retained on the node. The initial message owns the input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnInfo {
    pub tool: String,
    pub options: CallOptions,
    #[serde(flatten)]
    pub kind: SpawnKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpawnKind {
    ModelRun { call_id: Option<String> },
    ToolCall { call_id: String },
}

impl SpawnInfo {
    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn call_id(&self) -> Option<&str> {
        match &self.kind {
            SpawnKind::ModelRun { call_id } => call_id.as_deref(),
            SpawnKind::ToolCall { call_id } => Some(call_id),
        }
    }

    pub fn is_call(&self) -> bool {
        matches!(self.kind, SpawnKind::ToolCall { .. })
    }

    pub fn is_detached(&self) -> bool {
        self.options.mode.is_background()
    }
}

impl Spawn {
    pub(crate) fn into_parts(self) -> (SpawnInfo, Message) {
        let (kind, message) = match self.target {
            SpawnTarget::ModelRun { call_id, input } => (
                SpawnKind::ModelRun { call_id },
                Message::new(Role::User, input),
            ),
            SpawnTarget::ToolCall { call_id, params } => {
                let request = Content::new_tool_req(&call_id, &self.tool, Some(params.to_string()));
                (
                    SpawnKind::ToolCall { call_id },
                    Message::new(Role::Tool, vec![request]),
                )
            }
        };
        (
            SpawnInfo {
                tool: self.tool,
                options: self.options,
                kind,
            },
            message,
        )
    }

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
    spawn: Option<SpawnInfo>,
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
            self.spawn().map(SpawnInfo::tool).unwrap_or("-"),
            self.job().unwrap_or(-1),
            self.parent.unwrap_or(-1),
            self.spawn().is_some_and(SpawnInfo::is_detached),
            self.children.len(),
            self.contexts.len(),
            self.pending.len(),
            self.spawn().and_then(SpawnInfo::call_id).unwrap_or("-"),
        )
    }
}

impl Node {
    pub(crate) fn new(
        id: NodeId,
        parent: Option<NodeId>,
        created_at: i64,
        turn: Turn,
        spawn: Option<SpawnInfo>,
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

    pub fn spawn(&self) -> Option<&SpawnInfo> {
        self.spawn.as_ref()
    }

    /// Reconstruct the pending call from the recorded input, excluding prompt updates.
    pub fn approval(&self) -> Option<Spawn> {
        let spawn = self.spawn().filter(|_| self.phase.is_suspended())?;
        let target = match &spawn.kind {
            SpawnKind::ModelRun { call_id } => SpawnTarget::ModelRun {
                call_id: call_id.clone(),
                input: self.last_in_turn()?.message_data()?.content.clone(),
            },
            SpawnKind::ToolCall { call_id } => SpawnTarget::ToolCall {
                call_id: call_id.clone(),
                params: self.contexts.tool_input(call_id)?.0,
            },
        };
        Some(Spawn {
            tool: spawn.tool.clone(),
            options: spawn.options,
            target,
        })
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

    pub(crate) fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        if !phase.is_running() {
            self.job = None;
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
                self.spawn = Some(SpawnInfo {
                    tool,
                    options: CallOptions::default(),
                    kind: SpawnKind::ModelRun { call_id: None },
                })
            }
        }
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
                if self.spawn().is_some_and(SpawnInfo::is_call)
                    || context.by_turn.as_ref() != origin
                {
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
                    None if !data.role.is_tool()
                        || !self.spawn().is_some_and(SpawnInfo::is_call) =>
                    {
                        return;
                    }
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
}
