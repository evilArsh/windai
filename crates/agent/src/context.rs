use crate::block::BlockDelta;
use crate::tree::{NodeId, Phase, Spawn};
use ai::{Content, Message, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::mem;

/// One log entry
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
    },
    /// Appended prompt
    Prompt { data: Message },
    /// Call waiting for approval
    Approve {
        call_id: String,
        tool: String,
        args: Value,
    },
    /// Selected model
    Select { tool: String },
    /// Phase transition
    Phase { to: Phase },
    /// Streaming delta
    Delta { delta: Vec<BlockDelta> },
    /// Recorded fault
    Fault { error: String },
}

/// Why a message stopped
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    #[default]
    End,
    Aborted,
}

impl StopReason {
    pub fn is_end(&self) -> bool {
        matches!(self, Self::End)
    }
}

impl Context {
    fn new(node: NodeId, data: Kind) -> Self {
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
            Self::new(node, Kind::Prompt { data })
        } else {
            Self::new(node, Kind::Message { data, stop_reason })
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
        matches!(data.role, Role::System | Role::User)
            .then(|| Self::new(node, Kind::Prompt { data }))
    }

    pub fn approve(
        node: NodeId,
        call_id: impl Into<String>,
        tool: impl Into<String>,
        args: Value,
    ) -> Self {
        Self::new(
            node,
            Kind::Approve {
                call_id: call_id.into(),
                tool: tool.into(),
                args,
            },
        )
    }

    pub fn select(node: NodeId, tool: impl Into<String>) -> Self {
        Self::new(node, Kind::Select { tool: tool.into() })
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
            Kind::Spawn { .. }
                | Kind::Fork { .. }
                | Kind::Message { .. }
                | Kind::Prompt { .. }
                | Kind::Fault { .. }
        )
    }

    /// Whether it enters the request context of the node
    pub fn is_request_context(&self) -> bool {
        self.is_message() || matches!(&self.data, Kind::Prompt { data } if data.role.is_system())
    }

    fn into_request(mut self) -> Option<Self> {
        match self.data {
            Kind::Message { data, .. } | Kind::Prompt { data } if data.role.is_system() => {
                self.parent_id = None;
                self.data = Kind::Prompt { data };
            }
            Kind::Message { ref data, .. } if data.role.is_user() == self.parent_id.is_none() => (),
            _ => return None,
        }
        Some(self)
    }

    pub fn is_message(&self) -> bool {
        matches!(self.data, Kind::Message { .. })
    }

    pub fn message_data(&self) -> Option<&Message> {
        match &self.data {
            Kind::Message { data, .. } | Kind::Prompt { data } => Some(data),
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
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Contexts {
    entries: Vec<Context>,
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

    pub fn push(&mut self, context: Context) -> bool {
        let Some(context) = context.into_request() else {
            return false;
        };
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
                Kind::Message { data, stop_reason } => Some((data, *stop_reason)),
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
        self.entries
            .extend(contexts.into_iter().filter_map(Context::into_request));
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
