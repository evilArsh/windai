use crate::block::BlockDelta;
use crate::tools::CallOptions;
use crate::tree::{NodeId, Phase, Spawn};
use ai::{AdapterType, Content, Message, Model, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// First run of the node
    Spawn {
        parent: Option<NodeId>,
        data: Option<Spawn>,
    },
    /// One message
    Message {
        data: Message,
        #[serde(default, skip_serializing_if = "StopReason::is_end")]
        stop_reason: StopReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        updates: Option<PromptChanges>,
        /// Present only on a completed model response
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<ModelId>,
        #[serde(skip_serializing_if = "Option::is_none")]
        adapter: Option<AdapterType>,
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt_parts: Option<usize>,
    },
    /// System prompt retained in the request history
    Prompt {
        data: Message,
        #[serde(skip_serializing_if = "Option::is_none")]
        sources: Option<PromptSources>,
    },
    /// User prompt prepended to the next task
    PromptUpdate { data: Message },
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
            Kind::Message { data, .. }
            | Kind::Prompt { data, .. }
            | Kind::PromptUpdate { data } => Some(data),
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
                stop_reason,
                updates: None,
                model: None,
                adapter: None,
                prompt_parts: None,
            }
        }
    }

    pub(crate) fn interrupted_tool(call_id: &str, text: &str) -> Self {
        Self::message_with(
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result(
                    call_id,
                    Value::String(text.into()),
                )],
            ),
            StopReason::Aborted,
        )
    }

    pub fn prompt(data: Message) -> Option<Self> {
        match data.role {
            Role::System => Some(Self::Prompt {
                data,
                sources: None,
            }),
            Role::User => Some(Self::PromptUpdate { data }),
            _ => None,
        }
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
            Kind::Spawn { .. }
                | Kind::Message { .. }
                | Kind::Prompt { .. }
                | Kind::PromptUpdate { .. }
                | Kind::Fault { .. }
        )
    }

    /// Whether it enters the request context of the node
    pub fn is_request_context(&self) -> bool {
        matches!(self.data, Kind::Message { .. } | Kind::Prompt { .. })
    }

    pub fn message_data(&self) -> Option<&Message> {
        self.data.message_data()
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

/// Request context of a node
#[derive(Clone, Default)]
pub struct Contexts {
    entries: Vec<Context>,
    turns: HashMap<TurnId, Range<usize>>,
    requests: HashMap<String, usize>,
    tool_batch: Option<usize>,
    last_message: Option<usize>,
    latest_model_reply: Option<usize>,
    marked: Vec<usize>,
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

    /// First through last message of a turn, excluding its leading system prompts
    pub fn turn(&self, id: &TurnId) -> &[Context] {
        self.turns
            .get(id)
            .map_or(&[], |range| &self.entries[range.clone()])
    }

    pub fn tool_request(&self, id: &TurnId, call_id: &str) -> Option<&Context> {
        let request = self.entries.get(*self.requests.get(call_id)?)?;
        (&request.turn_id == id).then_some(request)
    }

    pub(crate) fn before_turn(&self, node: NodeId, id: &TurnId) -> Option<&[Context]> {
        let start = self.turns.get(id)?.start;
        let first = &self.entries[start];
        (first.node == node && first.message_data()?.role.is_user()).then(|| &self.entries[..start])
    }

    pub fn last_message(&self) -> Option<&Context> {
        self.entries.get(self.last_message?)
    }

    pub(crate) fn latest_model_reply(&self) -> Option<&Context> {
        self.entries.get(self.latest_model_reply?)
    }

    /// Markers are indexed only within the effective history, including inherited prefixes
    pub fn marked_entries(&self) -> impl DoubleEndedIterator<Item = &Context> {
        self.marked.iter().map(|&index| &self.entries[index])
    }

    pub fn push(&mut self, context: Context) -> bool {
        let index = self.entries.len();
        match &context.data {
            Kind::Prompt { data, .. } if data.role.is_system() => {}
            Kind::Message {
                data,
                updates,
                model,
                stop_reason,
                ..
            } if !data.role.is_system() && (data.role.is_user() || updates.is_none()) => {
                let range = self
                    .turns
                    .entry(context.turn_id.clone())
                    .or_insert(index..index);
                if range.start < range.end
                    && (data.role.is_user()
                        || self.last_message != Some(range.end - 1)
                        || self.entries[range.start].node != context.node)
                {
                    return false;
                }
                range.end = index + 1;
                self.last_message = Some(index);
                if data.role.is_assistant() && model.is_some() {
                    self.latest_model_reply = Some(index);
                }
                if data.role.is_assistant() && *stop_reason == StopReason::ToolCalls {
                    self.tool_batch = Some(index);
                    for part in &data.content {
                        if let Content::ToolCallReq { call_id, .. } = part {
                            self.requests.insert(call_id.clone(), index);
                        }
                    }
                } else if !data.role.is_tool() {
                    self.tool_batch = None;
                }
            }
            _ => return false,
        }
        if context.has_prompt_sync() {
            self.marked.push(index);
        }
        self.entries.push(context);
        true
    }

    /// History projected for a model request
    pub fn messages(&self) -> Vec<Message> {
        self.entries
            .iter()
            .filter_map(Context::message_data)
            .cloned()
            .collect()
    }

    pub fn extend(&mut self, contexts: impl IntoIterator<Item = Context>) {
        for context in contexts {
            self.push(context);
        }
    }

    pub(crate) fn unanswered(&self, turn: &TurnId) -> Vec<(&Context, usize, &str)> {
        let Some(index) = self.tool_batch else {
            return vec![];
        };
        let request = &self.entries[index];
        if request.turn_id != *turn {
            return vec![];
        }
        let Kind::Message { data, .. } = &request.data else {
            return vec![];
        };
        let responses: HashSet<_> = self.entries[index + 1..]
            .iter()
            .filter_map(Context::message_data)
            .filter(|message| message.role.is_tool())
            .flat_map(|message| &message.content)
            .filter_map(|part| match part {
                Content::ToolCallRes { call_id, .. } => Some(call_id),
                _ => None,
            })
            .collect();
        data.content
            .iter()
            .enumerate()
            .filter_map(|(index, part)| match part {
                Content::ToolCallReq { call_id, .. } if !responses.contains(call_id) => {
                    Some((request, index, call_id.as_str()))
                }
                _ => None,
            })
            .collect()
    }

    pub(crate) fn backfill(&mut self, turn: &TurnId) {
        if self.tool_batch.is_none() {
            return;
        }
        let missing: Vec<_> = self
            .unanswered(turn)
            .into_iter()
            .map(|(request, index, call_id)| Context {
                node: request.node,
                turn_id: turn.clone(),
                by_turn: request.by_turn.clone(),
                id: format!("{}:{index}:interrupted", request.id),
                at: request.at,
                data: Kind::interrupted_tool(call_id, "interrupted"),
            })
            .collect();
        self.tool_batch = None;
        if missing.is_empty() {
            return;
        }
        let end = self.turns[turn].end;
        // Prompts for the next turn may already follow the interrupted call
        let prompts = self.entries.split_off(end);
        self.marked
            .truncate(self.marked.partition_point(|index| *index < end));
        self.extend(missing);
        self.extend(prompts);
    }
}

#[cfg(test)]
mod tests {
    use super::{Context, Contexts, Kind, StopReason, TurnId};
    use crate::tree::Phase;
    use ai::{Content, Message, Role};
    use serde_json::json;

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
    fn single_and_bulk_insertion_index_only_the_request_history() {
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
            entry(Kind::prompt(user.message_data().unwrap().clone()).unwrap()),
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
    fn record_filter_covers_structural_entries_messages_prompts_and_faults() {
        let user = Message::new(Role::User, vec![Content::new_text("task")]);
        let turn = TurnId::generate();
        for kind in [
            Kind::Spawn {
                parent: Some(1),
                data: None,
            },
            Kind::message(user.clone()),
            Kind::prompt(user).unwrap(),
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
    fn backfill_preserves_turn_call_order_prompt_markers_and_content_indices() {
        let call = |id| Content::new_tool_req(id, "tool", None::<String>);
        let mut history = Contexts::default();
        let turn = TurnId::generate();
        let parent = TurnId::generate();
        let entry = |data| {
            let mut context = Context::new(7, turn.clone(), Kind::message(data));
            context.by_turn = Some(parent.clone());
            context
        };
        let user = entry(Message::new(Role::User, vec![Content::new_text("run")]));
        let mut request = entry(Message::new(
            Role::Assistant,
            vec![
                Content::new_text("calls"),
                call("first"),
                call("second"),
                call("last"),
            ],
        ));
        if let Kind::Message { stop_reason, .. } = &mut request.data {
            *stop_reason = StopReason::ToolCalls;
        }
        request.id = "request".into();
        request.at = 35;
        let result = entry(Message::new(
            Role::Tool,
            vec![Content::new_tool_result("second", json!(true))],
        ));
        let next = TurnId::generate();
        let prompt = Context::new(
            7,
            next.clone(),
            Kind::Prompt {
                data: Message::new(Role::System, vec![]),
                sources: Some(Default::default()),
            },
        );
        history.extend([user, request, result, prompt.clone()]);
        history.backfill(&turn);
        let repaired = &history.turn(&turn)[3..];
        assert_eq!(repaired.len(), 2);
        for (entry, (id, call_id)) in repaired.iter().zip([
            ("request:1:interrupted", "first"),
            ("request:3:interrupted", "last"),
        ]) {
            assert_eq!(entry.id, id);
            assert_eq!(entry.node, 7);
            assert_eq!(entry.at, 35);
            assert_eq!(entry.turn_id, turn);
            assert_eq!(entry.by_turn.as_ref(), Some(&parent));
            assert_eq!(entry.stop_reason(), Some(StopReason::Aborted));
            assert_eq!(
                entry.message_data(),
                Some(&Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(call_id, json!("interrupted"))],
                ))
            );
        }
        assert_eq!(history.tool_request(&turn, "second").unwrap().id, "request");
        assert!(history.tool_request(&next, "second").is_none());
        assert_eq!(history.marked_entries().next().unwrap().id, prompt.id);
        assert_eq!(history.last_message().unwrap().id, "request:3:interrupted");
        let once = serde_json::to_value(history.entries()).unwrap();
        history.backfill(&turn);
        assert_eq!(serde_json::to_value(history.entries()).unwrap(), once);
        history.push(Context::new(
            7,
            next.clone(),
            Kind::message(Message::new(Role::User, vec![])),
        ));
        assert_eq!(history.before_turn(7, &next).unwrap().len(), 6);
    }
}
