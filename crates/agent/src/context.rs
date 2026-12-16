use crate::block::BlockDelta;
use crate::tools::CallOptions;
use crate::tree::{NodeId, Phase, Spawn};
use ai::{Content, Message, Model, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::mem;
use std::sync::OnceLock;
use tools::ToolDelta;

pub type PromptSources = BTreeMap<String, [u8; 32]>;
pub type PromptChanges = BTreeMap<String, Option<[u8; 32]>>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModelId {
    pub source: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRun {
    pub id: ModelId,
    pub is_llm: bool,
}

impl From<&Model> for ModelRun {
    fn from(model: &Model) -> Self {
        Self {
            id: model.into(),
            is_llm: model.adapter.is_llm(),
        }
    }
}

impl From<&Model> for ModelId {
    fn from(model: &Model) -> Self {
        Self {
            source: model.source.clone(),
            name: model.name.clone(),
        }
    }
}

/// A node event, optionally retained in the session log
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Context {
    /// Owning node
    pub node: NodeId,
    /// Unique identifier of the log entry
    pub id: String,
    /// Id of the user message of the owning task
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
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
    /// The child inherits the parent context before upto, which is the last user message
    Fork { from: NodeId, upto: String },
    /// One message
    Message {
        data: Message,
        #[serde(default, skip_serializing_if = "StopReason::is_end")]
        stop_reason: StopReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        updates: Option<PromptChanges>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<ModelRun>,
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
    /// Selected model
    Select { model: ModelId },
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
    fn from_prompt(data: Message) -> Option<Self> {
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
    pub(crate) fn new(node: NodeId, data: Kind) -> Self {
        Self {
            node,
            id: nanoid::nanoid!(),
            parent_id: None,
            at: chrono::Utc::now().timestamp_millis(),
            data,
        }
    }

    pub fn spawn(node: NodeId, parent: Option<NodeId>, spawn: Option<Spawn>) -> Self {
        Self::new(
            node,
            Kind::Spawn {
                parent,
                data: spawn,
            },
        )
    }

    pub fn fork(node: NodeId, from: NodeId, upto: impl Into<String>) -> Self {
        Self::new(
            node,
            Kind::Fork {
                from,
                upto: upto.into(),
            },
        )
    }

    pub fn message(node: NodeId, data: Message) -> Self {
        Self::message_with(node, data, StopReason::End)
    }

    pub fn message_with(node: NodeId, data: Message, stop_reason: StopReason) -> Self {
        if data.role.is_system() {
            Self::new(
                node,
                Kind::Prompt {
                    data,
                    sources: None,
                },
            )
        } else {
            Self::new(
                node,
                Kind::Message {
                    data,
                    stop_reason,
                    updates: None,
                    model: None,
                    prompt_parts: None,
                },
            )
        }
    }

    pub(crate) fn interrupted_tool(&self, node: NodeId, call_id: &str, text: &str) -> Self {
        let message = Message::new(
            Role::Tool,
            vec![Content::new_tool_result(
                call_id,
                Value::String(text.into()),
            )],
        );
        let mut result = Self::message_with(node, message, StopReason::Aborted);
        result.parent_id = self.parent_id.clone();
        result
    }

    pub fn prompt(node: NodeId, data: Message) -> Option<Self> {
        Kind::from_prompt(data).map(|kind| Self::new(node, kind))
    }

    pub fn approve(
        node: NodeId,
        call_id: impl Into<String>,
        tool: impl Into<String>,
        args: Value,
        options: CallOptions,
    ) -> Self {
        Self::new(
            node,
            Kind::Approve {
                call_id: call_id.into(),
                tool: tool.into(),
                args,
                options,
            },
        )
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

    pub fn select(node: NodeId, model: ModelId) -> Self {
        Self::new(node, Kind::Select { model })
    }

    pub fn phase(node: NodeId, to: Phase) -> Self {
        Self::new(node, Kind::Phase { to })
    }

    pub fn delta(node: NodeId, delta: Vec<BlockDelta>) -> Self {
        Self::new(node, Kind::Delta { delta })
    }

    pub fn fault(node: NodeId, error: impl Into<String>) -> Self {
        Self::new(
            node,
            Kind::Fault {
                error: error.into(),
            },
        )
    }

    /// Whether it goes into the session log
    pub fn should_record(&self) -> bool {
        matches!(
            self.data,
            Kind::Select { .. }
                | Kind::Spawn { .. }
                | Kind::Fork { .. }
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

    fn into_request(mut self) -> Option<Self> {
        match self.data {
            Kind::Prompt { ref data, .. } if data.role.is_system() => self.parent_id = None,
            Kind::Message {
                ref data,
                ref updates,
                ..
            } if !data.role.is_system()
                && data.role.is_user() == self.parent_id.is_none()
                && (data.role.is_user() || updates.is_none()) => {}
            _ => return None,
        }
        Some(self)
    }

    pub fn is_message(&self) -> bool {
        matches!(self.data, Kind::Message { .. })
    }

    pub fn message_data(&self) -> Option<&Message> {
        match &self.data {
            Kind::Message { data, .. }
            | Kind::Prompt { data, .. }
            | Kind::PromptUpdate { data } => Some(data),
            _ => None,
        }
    }

    pub fn model_run(&self) -> Option<&ModelRun> {
        match &self.data {
            Kind::Message { model, .. } => model.as_ref(),
            _ => None,
        }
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
    marked: OnceLock<Vec<usize>>,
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

    /// Markers are indexed only within the effective history, including inherited prefixes
    pub fn marked_entries(&self) -> impl DoubleEndedIterator<Item = &Context> {
        self.marked
            .get_or_init(|| {
                self.entries
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| entry.has_prompt_sync().then_some(index))
                    .collect()
            })
            .iter()
            .map(|&index| &self.entries[index])
    }

    pub fn push(&mut self, context: Context) -> bool {
        let Some(context) = context.into_request() else {
            return false;
        };
        if context.has_prompt_sync()
            && let Some(marked) = self.marked.get_mut()
        {
            marked.push(self.entries.len());
        }
        self.entries.push(context);
        true
    }

    pub fn last(&self) -> Option<&Message> {
        self.last_message().map(|(message, _)| message)
    }

    /// Last message and its stop reason
    pub fn last_message(&self) -> Option<(&Message, StopReason)> {
        self.entries
            .iter()
            .rev()
            .find_map(|context| match &context.data {
                Kind::Message {
                    data, stop_reason, ..
                } => Some((data, *stop_reason)),
                _ => None,
            })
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

    pub(crate) fn unanswered(&self) -> Vec<(&Context, usize, &str)> {
        let mut missing = Vec::new();
        let mut responses = HashMap::new();
        for entry in self.entries.iter().rev() {
            let Kind::Message { data, .. } = &entry.data else {
                continue;
            };
            // every call of the previous task was delivered before the next task started
            if data.role.is_user() {
                break;
            }
            let Some(anchor) = &entry.parent_id else {
                continue;
            };
            let before = missing.len();
            for (index, part) in data.content.iter().enumerate().rev() {
                match part {
                    Content::ToolCallRes { call_id, .. } if data.role.is_tool() => {
                        *responses.entry((anchor, call_id)).or_insert(0usize) += 1;
                    }
                    Content::ToolCallReq { call_id, .. } if data.role.is_assistant() => {
                        match responses.get_mut(&(anchor, call_id)) {
                            Some(count) if *count > 0 => *count -= 1,
                            _ => missing.push((entry, index, call_id.as_str())),
                        }
                    }
                    _ => (),
                }
            }
            // this round adds no gap, so earlier rounds add none either
            if data.role.is_assistant() && missing.len() == before {
                break;
            }
        }
        missing.reverse();
        missing
    }

    pub(crate) fn backfill(&mut self) {
        let mut missing = HashMap::<String, Vec<Context>>::new();
        for (request, index, call_id) in self.unanswered() {
            if let Some(anchor) = &request.parent_id {
                let mut result = request.interrupted_tool(request.node, call_id, "interrupted");
                result.id = format!("{}:{index}:interrupted", request.id);
                result.at = request.at;
                missing.entry(anchor.clone()).or_default().push(result);
            }
        }
        if missing.is_empty() {
            return;
        }
        self.marked.take();
        // appended at the end of the owning task, keeping later rounds in order
        for entry in mem::take(&mut self.entries).into_iter().rev() {
            if let Some(results) = entry.parent_id.as_ref().and_then(|id| missing.remove(id)) {
                self.entries.extend(results.into_iter().rev());
            }
            self.entries.push(entry);
        }
        self.entries.reverse();
    }
}

#[cfg(test)]
mod tests {
    use super::{Context, Contexts, Kind, ModelId, StopReason};
    use crate::tree::Phase;
    use ai::{Content, Message, Role};
    use serde_json::json;

    #[test]
    fn message_records_default_to_end_and_omit_absent_fields() {
        let user = json!({
            "node": 3, "id": "task", "at": 17, "kind": "message",
            "data": {
                "role": "user", "content": [{"kind": "text", "content": "go"}],
                "created_at": null, "usage": null
            }
        });
        let entry: Context = serde_json::from_value(user.clone()).unwrap();
        assert_eq!(entry.stop_reason(), Some(StopReason::End));
        assert_eq!(entry.parent_id, None);
        assert_eq!(serde_json::to_value(entry).unwrap(), user);

        let aborted = json!({
            "node": 3, "id": "reply", "at": 18, "kind": "message",
            "parent_id": "task", "stop_reason": "aborted",
            "data": {"role": "assistant", "content": [], "created_at": null, "usage": null}
        });
        let entry: Context = serde_json::from_value(aborted.clone()).unwrap();
        assert_eq!(entry.stop_reason(), Some(StopReason::Aborted));
        assert_eq!(entry.parent_id.as_deref(), Some("task"));
        assert_eq!(serde_json::to_value(entry).unwrap(), aborted);
    }

    #[test]
    fn single_and_bulk_insertion_apply_the_same_request_projection() {
        let system = Message::new(Role::System, vec![Content::new_text("system")]);
        let prompt = Context::message(1, system.clone());
        let user = Context::message(1, Message::new(Role::User, vec![Content::new_text("task")]));
        let orphan = Context::message_with(
            1,
            Message::new(Role::Assistant, vec![Content::new_text("end")]),
            StopReason::Aborted,
        );
        let reply = Context {
            parent_id: Some(user.id.clone()),
            ..orphan.clone()
        };
        let inputs = [
            prompt.clone(),
            user.clone(),
            Context::prompt(1, user.message_data().unwrap().clone()).unwrap(),
            orphan,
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
            assert_eq!(entries[0].id, prompt.id);
            assert!(matches!(&entries[0].data, Kind::Prompt { data, .. } if data == &system));
            assert!(entries[0].parent_id.is_none());
            assert_eq!(entries[1].id, user.id);
            assert_eq!(entries[2].id, reply.id);
            assert_eq!(entries[2].parent_id, reply.parent_id);
            assert_eq!(entries[2].stop_reason(), Some(StopReason::Aborted));
        }
    }

    #[test]
    fn record_filter_covers_structural_entries_messages_prompts_and_faults() {
        let user = Message::new(Role::User, vec![Content::new_text("task")]);
        for entry in [
            Context::spawn(2, Some(1), None),
            Context::fork(2, 1, "task"),
            Context::message(2, user.clone()),
            Context::prompt(2, user).unwrap(),
            Context::fault(2, "failed"),
            Context::select(
                2,
                ModelId {
                    source: "demo".into(),
                    name: "chat".into(),
                },
            ),
        ] {
            assert!(entry.should_record(), "{:?}", entry.data);
        }
        for entry in [
            Context::approve(2, "id", "tool", json!({}), Default::default()),
            Context::phase(2, Phase::Done),
            Context::delta(2, vec![]),
        ] {
            assert!(!entry.should_record(), "{:?}", entry.data);
        }
    }

    #[test]
    fn backfill_preserves_call_order_and_uses_the_original_content_indices() {
        let call = |id| Content::new_tool_req(id, "tool", None::<String>);
        let mut history = Contexts::default();
        let user = Context::message(7, Message::new(Role::User, vec![Content::new_text("run")]));
        let mut request = Context::message(
            7,
            Message::new(
                Role::Assistant,
                vec![
                    Content::new_text("calls"),
                    call("repeat"),
                    call("repeat"),
                    call("last"),
                ],
            ),
        );
        request.id = "request".into();
        request.at = 35;
        request.parent_id = Some(user.id.clone());
        let mut result = Context::message(
            7,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("repeat", json!(true))],
            ),
        );
        result.parent_id = Some(user.id.clone());
        history.extend([user.clone(), request, result]);

        history.backfill();
        let repaired = &history.entries()[3..];
        assert_eq!(repaired.len(), 2);
        for (entry, (id, call_id)) in repaired.iter().zip([
            ("request:1:interrupted", "repeat"),
            ("request:3:interrupted", "last"),
        ]) {
            assert_eq!(entry.id, id);
            assert_eq!(entry.node, 7);
            assert_eq!(entry.at, 35);
            assert_eq!(entry.parent_id.as_deref(), Some(user.id.as_str()));
            assert_eq!(entry.stop_reason(), Some(StopReason::Aborted));
            assert_eq!(
                entry.message_data(),
                Some(&Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(call_id, json!("interrupted"))],
                ))
            );
        }
        let once = serde_json::to_value(history.entries()).unwrap();
        history.backfill();
        assert_eq!(serde_json::to_value(history.entries()).unwrap(), once);
    }
}
