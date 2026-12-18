use crate::block::BlockDelta;
use crate::tools::CallOptions;
use crate::tree::{NodeId, Phase, SpawnInfo};
use ai::{AdapterType, Content, Message, Model, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use tools::ToolDelta;

pub type PromptSources = BTreeMap<String, [u8; 32]>;
pub type PromptChanges = BTreeMap<String, Option<[u8; 32]>>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModelId {
    pub source: String,
    pub name: String,
}

impl From<&Model> for ModelId {
    fn from(model: &Model) -> Self {
        Self {
            source: model.source.clone(),
            name: model.name.clone(),
        }
    }
}

/// Identifies one task on one node across all of its model requests
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(Arc<str>);

impl TurnId {
    pub fn generate() -> Self {
        Self(nanoid::nanoid!().into())
    }
}

/// A node event, optionally retained in the session log
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Context {
    /// Owning node
    pub node: NodeId,
    /// Unique identifier of the log entry
    pub id: String,
    pub turn_id: TurnId,
    /// Parent turn that dispatched this turn, including background calls
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_turn: Option<TurnId>,
    /// Timestamp in milliseconds
    pub at: i64,
    #[serde(flatten)]
    pub data: Kind,
}

/// Log payload
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    /// Node creation before input and approval
    Spawn {
        parent: Option<NodeId>,
        data: Option<SpawnInfo>,
    },
    /// One message
    Message {
        data: Message,
        /// User-level context prepended to the task when building a model request.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        prompts: Vec<Content>,
        #[serde(default, skip_serializing_if = "StopReason::is_end")]
        stop_reason: StopReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        updates: Option<PromptChanges>,
        /// Present only on a completed model response
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<ModelId>,
        #[serde(skip_serializing_if = "Option::is_none")]
        adapter: Option<AdapterType>,
    },
    /// System prompt retained in the request history
    Prompt {
        data: Message,
        #[serde(skip_serializing_if = "Option::is_none")]
        sources: Option<PromptSources>,
    },
    /// Call waiting for approval
    Approve {
        call_id: String,
        tool: String,
        args: Value,
        #[serde(default)]
        options: CallOptions,
    },
    /// Phase transition
    Phase { to: Phase },
    /// Streaming delta
    Delta { delta: Vec<BlockDelta> },
    /// Live tool output omitted from the session log
    ToolDelta {
        call_id: String,
        delta: Vec<ToolDelta>,
    },
    /// Recorded fault
    Fault { error: String },
}

impl Kind {
    pub fn message_data(&self) -> Option<&Message> {
        match self {
            Kind::Message { data, .. } | Kind::Prompt { data, .. } => Some(data),
            _ => None,
        }
    }

    pub fn message(data: Message) -> Self {
        Self::message_with(data, StopReason::End)
    }

    pub fn message_with(data: Message, stop_reason: StopReason) -> Self {
        if data.role.is_system() {
            Self::Prompt {
                data,
                sources: None,
            }
        } else {
            Self::Message {
                data,
                prompts: Vec::new(),
                stop_reason,
                updates: None,
                model: None,
                adapter: None,
            }
        }
    }

    pub(crate) fn aborted_tool(call_id: &str) -> Self {
        Self::message_with(
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result(
                    call_id,
                    Value::String("aborted".into()),
                )],
            ),
            StopReason::Aborted,
        )
    }
}

/// Why a message stopped
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    #[default]
    End,
    ToolCalls,
    Failed,
    Denied,
    Aborted,
}

impl StopReason {
    pub fn is_end(&self) -> bool {
        matches!(self, Self::End)
    }
}

impl Context {
    pub fn new(node: NodeId, turn_id: TurnId, data: Kind) -> Self {
        Self {
            node,
            id: nanoid::nanoid!(),
            turn_id,
            by_turn: None,
            at: chrono::Utc::now().timestamp_millis(),
            data,
        }
    }

    pub fn has_prompt_sync(&self) -> bool {
        matches!(
            self.data,
            Kind::Prompt {
                sources: Some(_),
                ..
            } | Kind::Message {
                updates: Some(_),
                ..
            }
        )
    }

    /// Whether it goes into the session log
    pub fn should_record(&self) -> bool {
        matches!(
            self.data,
            Kind::Spawn { .. } | Kind::Message { .. } | Kind::Prompt { .. } | Kind::Fault { .. }
        )
    }

    /// Whether it belongs in the node's message history
    pub fn is_request_context(&self) -> bool {
        matches!(self.data, Kind::Message { .. } | Kind::Prompt { .. })
    }

    /// The recorded message without any attached user-level prompts.
    pub fn message_data(&self) -> Option<&Message> {
        self.data.message_data()
    }

    pub fn prompts(&self) -> &[Content] {
        match &self.data {
            Kind::Message { prompts, .. } => prompts,
            _ => &[],
        }
    }

    pub fn model(&self) -> Option<&ModelId> {
        match &self.data {
            Kind::Message { model, .. } => model.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn is_terminal_reply(&self) -> bool {
        matches!(&self.data, Kind::Message { data, stop_reason, .. }
            if data.role.is_assistant() && *stop_reason != StopReason::ToolCalls)
    }

    pub fn stop_reason(&self) -> Option<StopReason> {
        match &self.data {
            Kind::Message { stop_reason, .. } => Some(*stop_reason),
            _ => None,
        }
    }
}

/// Node history. The UI reads entries, while providers receive messages().
#[derive(Clone, Default)]
pub struct Contexts {
    entries: Vec<Context>,
}

impl From<&[Context]> for Contexts {
    fn from(entries: &[Context]) -> Self {
        Self {
            entries: entries.to_vec(),
        }
    }
}

impl Contexts {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[Context] {
        &self.entries
    }

    fn message_entries(&self) -> impl DoubleEndedIterator<Item = (usize, &Context, &Message)> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match &entry.data {
                Kind::Message { data, .. } => Some((index, entry, data)),
                _ => None,
            })
    }

    fn turn_messages(&self, id: &TurnId) -> impl Iterator<Item = (usize, &Context, &Message)> {
        self.message_entries()
            .rev()
            .skip_while(move |(_, entry, _)| &entry.turn_id != id)
            .take_while(move |(_, entry, _)| &entry.turn_id == id)
    }

    fn turn_range(&self, id: &TurnId) -> Option<Range<usize>> {
        let mut messages = self.turn_messages(id);
        let (last, ..) = messages.next()?;
        let first = messages.last().map_or(last, |(index, ..)| index);
        Some(first..last + 1)
    }

    /// First through last message of a turn, excluding its leading system prompts
    pub fn turn(&self, id: &TurnId) -> &[Context] {
        self.turn_range(id)
            .map_or(&[], |range| &self.entries[range])
    }

    pub fn tool_request(&self, id: &TurnId, call_id: &str) -> Option<&Context> {
        self.tool_call(id, call_id).map(|(entry, _)| entry)
    }

    pub(crate) fn tool_call(&self, id: &TurnId, call_id: &str) -> Option<(&Context, &str)> {
        self.turn_messages(id).find_map(|(_, entry, message)| {
            if !message.role.is_assistant() || entry.stop_reason() != Some(StopReason::ToolCalls) {
                return None;
            }
            message.content.iter().find_map(|part| match part {
                Content::ToolCallReq {
                    call_id: id,
                    call_name,
                    ..
                } if id == call_id => Some((entry, call_name.as_str())),
                _ => None,
            })
        })
    }

    pub(crate) fn before_turn(&self, node: NodeId, id: &TurnId) -> Option<&[Context]> {
        let start = self.turn_range(id)?.start;
        let first = &self.entries[start];
        (first.node == node && first.message_data()?.role.is_user()).then(|| &self.entries[..start])
    }

    pub(crate) fn fork(&self, node: NodeId, turn: &TurnId) -> Option<Self> {
        Some(Self::from(self.before_turn(node, turn)?))
    }

    /// A tool node holds the inherited prefix followed by its own invocation at launch.
    pub(crate) fn tool_input(&self, id: &str) -> Option<(Value, &[Context])> {
        let (entry, history) = self.entries.split_last()?;
        let input = entry.message_data()?;
        let [
            Content::ToolCallReq {
                call_id,
                call_arguments: Some(args),
                ..
            },
        ] = input.content.as_slice()
        else {
            return None;
        };
        if !input.role.is_tool() || call_id != id {
            return None;
        }
        Some((serde_json::from_str(args).ok()?, history))
    }

    pub fn last_message(&self) -> Option<&Context> {
        self.message_entries()
            .next_back()
            .map(|(_, entry, _)| entry)
    }

    pub(crate) fn latest_model_reply(&self) -> Option<&Context> {
        self.message_entries()
            .rev()
            .find_map(|(_, entry, message)| {
                (message.role.is_assistant() && entry.model().is_some()).then_some(entry)
            })
    }

    pub fn marked_entries(&self) -> impl DoubleEndedIterator<Item = &Context> {
        self.entries.iter().filter(|entry| entry.has_prompt_sync())
    }

    pub fn push(&mut self, context: Context) -> bool {
        self.insert(context, false)
    }

    pub(crate) fn insert(&mut self, context: Context, replay: bool) -> bool {
        let accepted = match &context.data {
            Kind::Prompt { data, .. } => data.role.is_system(),
            Kind::Message {
                data,
                prompts,
                updates,
                ..
            } => {
                !data.role.is_system()
                    && (data.role.is_user() || (prompts.is_empty() && updates.is_none()))
                    && self.accepts_message(&context, data, replay)
            }
            _ => false,
        };
        if accepted {
            self.entries.push(context);
        }
        accepted
    }

    fn accepts_message(&self, context: &Context, message: &Message, replay: bool) -> bool {
        let mut messages = self.message_entries().rev();
        let Some((_, last, previous)) = messages.next() else {
            return true;
        };
        if last.turn_id != context.turn_id {
            return !messages.any(|(_, entry, _)| entry.turn_id == context.turn_id);
        }
        if last.node != context.node {
            return false;
        }
        if !message.role.is_user() {
            return true;
        }
        if !replay {
            return previous.role.is_tool();
        }
        // Lost tool results must not hide a queued input.
        (previous.role.is_tool() || last.stop_reason() == Some(StopReason::ToolCalls))
            && !messages
                .take_while(|(_, entry, _)| entry.turn_id == context.turn_id)
                .any(|(_, entry, _)| entry.id == context.id)
    }

    /// A tool response can only answer the immediately preceding batch on the same node and turn.
    fn batches(&self) -> impl DoubleEndedIterator<Item = &[Context]> {
        self.entries.chunk_by(|prev, next| {
            next.message_data().is_some_and(|msg| msg.role.is_tool())
                && prev.node == next.node
                && prev.turn_id == next.turn_id
        })
    }

    /// Build provider messages with user prompts prepended and incomplete tool exchanges omitted.
    pub fn messages(&self) -> Vec<Message> {
        let mut messages = Vec::with_capacity(self.len());
        for batch in self.batches() {
            let Some(first) = batch[0].message_data() else {
                continue;
            };
            if first.role.is_tool() {
                continue;
            }
            let prompts = batch[0].prompts();
            if batch[0].stop_reason() == Some(StopReason::ToolCalls)
                || call_ids(&first.content).next().is_some()
                || call_ids(prompts).next().is_some()
            {
                if first.role.is_assistant() && complete_batch(first, &batch[1..]) {
                    messages.extend(batch.iter().filter_map(Context::message_data).cloned());
                }
            } else if !prompts.is_empty() {
                messages.push(Message {
                    role: first.role,
                    content: prompts.iter().chain(&first.content).cloned().collect(),
                    meta: first.meta,
                });
            } else {
                messages.push(first.clone());
            }
        }
        messages
    }

    pub fn extend(&mut self, contexts: impl IntoIterator<Item = Context>) {
        for context in contexts {
            self.push(context);
        }
    }

    pub(crate) fn unanswered(&self, turn: &TurnId) -> impl Iterator<Item = &str> {
        self.batches()
            .next_back()
            .filter(|batch| {
                &batch[0].turn_id == turn && batch[0].stop_reason() == Some(StopReason::ToolCalls)
            })
            .into_iter()
            .flat_map(|batch| {
                let results = result_ids(&batch[1..]);
                batch[0]
                    .message_data()
                    .into_iter()
                    .flat_map(|message| call_ids(&message.content))
                    .filter(move |id| !results.clone().any(|result| result == *id))
            })
    }
}

fn call_ids(content: &[Content]) -> impl Iterator<Item = &str> + Clone {
    content.iter().filter_map(|part| match part {
        Content::ToolCallReq { call_id, .. } => Some(call_id.as_str()),
        _ => None,
    })
}

pub(crate) fn checked_call_ids(
    message: &Message,
) -> Result<impl Iterator<Item = &str> + Clone, &'static str> {
    let calls = call_ids(&message.content);
    for (index, id) in calls.clone().enumerate() {
        if id.trim().is_empty() {
            return Err("missing tool call ID");
        }
        if calls.clone().take(index).any(|earlier| earlier == id) {
            return Err("the result repeats a tool call ID");
        }
    }
    Ok(calls)
}

fn result_ids(replies: &[Context]) -> impl Iterator<Item = &str> + Clone {
    replies
        .iter()
        .filter_map(Context::message_data)
        .flat_map(|msg| &msg.content)
        .filter_map(|part| match part {
            Content::ToolCallRes { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
}

fn complete_batch(request: &Message, replies: &[Context]) -> bool {
    let Ok(mut calls) = checked_call_ids(request) else {
        return false;
    };
    let results = result_ids(replies);
    let count = calls.clone().count();
    count > 0
        && count == results.clone().count()
        && calls.all(|id| results.clone().any(|result| result == id))
}

#[cfg(test)]
mod tests {
    use super::{Context, Contexts, Kind, StopReason, TurnId};
    use crate::tree::Phase;
    use ai::{Content, Message, Role};
    use serde_json::json;
    use std::slice;

    #[test]
    fn records_carry_a_turn_and_omit_absent_fields() {
        let user = json!({
            "node": 3, "id": "input", "turn_id": "task", "at": 17, "kind": "message",
            "data": {
                "role": "user", "content": [{"kind": "text", "content": "go"}],
                "created_at": null, "usage": null
            }
        });
        let entry: Context = serde_json::from_value(user.clone()).unwrap();
        assert_eq!(entry.stop_reason(), Some(StopReason::End));
        assert_eq!(entry.by_turn, None);
        assert_eq!(serde_json::to_value(&entry).unwrap(), user);

        let aborted = json!({
            "node": 4, "id": "reply", "at": 18, "kind": "message",
            "turn_id": "child", "by_turn": "task", "stop_reason": "aborted",
            "data": {"role": "assistant", "content": [], "created_at": null, "usage": null}
        });
        let child: Context = serde_json::from_value(aborted.clone()).unwrap();
        assert_eq!(child.stop_reason(), Some(StopReason::Aborted));
        assert_eq!(child.by_turn, Some(entry.turn_id));
        assert_eq!(serde_json::to_value(child).unwrap(), aborted);
    }

    #[test]
    fn single_and_bulk_insertion_keep_only_the_request_history() {
        let turn = TurnId::generate();
        let entry = |kind| Context::new(1, turn.clone(), kind);
        let system = Message::new(Role::System, vec![Content::new_text("system")]);
        let prompt = entry(Kind::message(system.clone()));
        let user = entry(Kind::message(Message::new(
            Role::User,
            vec![Content::new_text("task")],
        )));
        let reply = entry(Kind::message_with(
            Message::new(Role::Assistant, vec![Content::new_text("end")]),
            StopReason::Aborted,
        ));
        let inputs = [
            prompt.clone(),
            user.clone(),
            entry(Kind::Phase { to: Phase::Running }),
            user.clone(),
            reply.clone(),
        ];
        let mut single = Contexts::default();
        for input in inputs.iter().cloned() {
            single.push(input);
        }
        let mut bulk = Contexts::default();
        bulk.extend(inputs);
        for history in [single, bulk] {
            let entries = history.entries();
            assert_eq!(entries.len(), 3);
            assert_eq!(history.before_turn(1, &turn).unwrap()[0].id, prompt.id);
            assert!(history.before_turn(2, &turn).is_none());
            assert!(matches!(&entries[0].data, Kind::Prompt { data, .. } if data == &system));
            assert_eq!(history.turn(&turn)[0].id, user.id);
            assert_eq!(history.turn(&turn).len(), 2);
            assert_eq!(history.last_message().unwrap().id, reply.id);
            assert_eq!(entries[2].stop_reason(), Some(StopReason::Aborted));
        }
    }

    #[test]
    fn user_messages_can_follow_multiple_tool_batches_within_a_turn() {
        let turn = TurnId::generate();
        let other = TurnId::generate();
        let message = |node, turn: &TurnId, role| {
            Context::new(
                node,
                turn.clone(),
                Kind::message(Message::new(role, vec![])),
            )
        };
        let mut history = Contexts::default();
        let first = message(1, &turn, Role::User);
        assert!(history.push(first.clone()));
        assert!(!history.push(message(1, &turn, Role::User)));
        for id in ["first", "second"] {
            let request = Context::new(
                1,
                turn.clone(),
                Kind::message_with(
                    Message::new(
                        Role::Assistant,
                        vec![Content::new_tool_req(id, "tool", None::<String>)],
                    ),
                    StopReason::ToolCalls,
                ),
            );
            assert!(history.push(request.clone()));
            assert!(!history.push(message(1, &turn, Role::User)));
            assert!(history.push(Context::new(
                1,
                turn.clone(),
                Kind::message(Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(id, json!(true))],
                ))
            )));
            assert!(history.push(message(1, &turn, Role::System)));
            assert!(!history.push(message(2, &turn, Role::User)));
            assert!(history.push(message(1, &turn, Role::User)));
            assert_eq!(history.tool_request(&turn, id).unwrap().id, request.id);
            assert!(history.unanswered(&turn).next().is_none());
        }
        assert!(history.push(message(1, &turn, Role::Assistant)));
        assert!(!history.push(message(1, &turn, Role::User)));
        assert!(history.push(message(1, &other, Role::System)));
        assert!(history.push(message(1, &other, Role::User)));
        assert!(!history.push(message(1, &turn, Role::Tool)));
        assert!(!history.push(message(1, &turn, Role::User)));
        let mut replayed = Contexts::default();
        replayed.extend(history.entries().iter().cloned());
        for log in [history, replayed] {
            assert_eq!(log.turn(&turn).len(), 10);
            assert_eq!(log.turn(&turn)[0].id, first.id);
            assert_eq!(log.turn(&other).len(), 1);
            assert_eq!(log.before_turn(1, &other).unwrap().len(), 11);
            assert!(log.before_turn(1, &turn).unwrap().is_empty());
        }
    }

    #[test]
    fn record_filter_covers_structural_entries_messages_prompts_and_faults() {
        let user = Message::new(Role::User, vec![Content::new_text("task")]);
        let turn = TurnId::generate();
        for kind in [
            Kind::Spawn {
                parent: Some(1),
                data: None,
            },
            Kind::message(user),
            Kind::message(Message::new(
                Role::System,
                vec![Content::new_text("system")],
            )),
            Kind::Fault {
                error: "failed".into(),
            },
        ] {
            assert!(Context::new(2, turn.clone(), kind).should_record());
        }
        for kind in [
            Kind::Approve {
                call_id: "id".into(),
                tool: "tool".into(),
                args: json!({}),
                options: Default::default(),
            },
            Kind::Phase { to: Phase::Done },
            Kind::Delta { delta: vec![] },
            Kind::ToolDelta {
                call_id: "id".into(),
                delta: vec![],
            },
        ] {
            assert!(!Context::new(2, turn.clone(), kind).should_record());
        }
    }

    #[test]
    fn an_incomplete_batch_is_visible_but_omitted_from_requests_and_forks() {
        let mut history = Contexts::default();
        let turn = TurnId::generate();
        let next = TurnId::generate();
        let call = |id| Content::new_tool_req(id, "tool", None::<String>);
        let user = Message::new(Role::User, vec![Content::new_text("run")]);
        let request = Context::new(
            7,
            turn.clone(),
            Kind::message_with(
                Message::new(
                    Role::Assistant,
                    vec![call("first"), call("second"), call("last")],
                ),
                StopReason::ToolCalls,
            ),
        );
        history.extend([
            Context::new(7, turn.clone(), Kind::message(user.clone())),
            request.clone(),
            Context::new(
                7,
                turn.clone(),
                Kind::message(Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result("second", json!(true))],
                )),
            ),
        ]);
        assert!(history.unanswered(&turn).eq(["first", "last"]));
        assert_eq!(
            history.tool_request(&turn, "second").unwrap().id,
            request.id
        );
        assert_eq!(history.messages().as_slice(), slice::from_ref(&user));
        let system = Message::new(Role::System, vec![Content::new_text("system")]);
        let prompt = Context::new(
            7,
            next.clone(),
            Kind::Prompt {
                data: system.clone(),
                sources: Some(Default::default()),
            },
        );
        history.extend([
            prompt.clone(),
            Context::new(
                7,
                next.clone(),
                Kind::message(Message::new(Role::User, vec![])),
            ),
        ]);
        let fork = history.fork(7, &next).unwrap();
        assert_eq!(fork.len(), 4);
        assert_eq!(fork.messages(), [user, system]);
        assert_eq!(fork.marked_entries().next().unwrap().id, prompt.id);
        assert!(fork.tool_request(&next, "second").is_none());
    }
}
