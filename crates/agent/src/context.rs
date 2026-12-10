use crate::block::BlockDelta;
use crate::tree::{NodeId, Phase, Spawn};
use ai::{Content, Message, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::mem;

/// 一条日志
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Context {
    /// 所属节点
    pub node: NodeId,
    /// 日志条目的唯一标识
    pub id: String,
    /// 所属任务的用户消息 id
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// 毫秒时间戳
    pub at: i64,
    #[serde(flatten)]
    pub data: Kind,
}

/// 日志内容
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    /// 节点首次运行
    Spawn {
        parent: Option<NodeId>,
        data: Option<Spawn>,
    },
    /// 子节点继承父节点在 upto 之前的上下文, upto 是最后一条 user 消息
    Fork { from: NodeId, upto: String },
    /// 一条消息
    Message {
        data: Message,
        #[serde(default, skip_serializing_if = "StopReason::is_end")]
        stop_reason: StopReason,
    },
    /// 追加的提示词
    Prompt { data: Message },
    /// 待批准的调用
    Approve {
        call_id: String,
        tool: String,
        args: Value,
    },
    /// 选定的模型
    Select { tool: String },
    /// 阶段迁移
    Phase { to: Phase },
    /// 流式增量
    Delta { delta: Vec<BlockDelta> },
    /// 故障记录
    Fault { error: String },
}

/// 消息的结束原因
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

    /// 是否写入会话日志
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

    /// 是否进入节点的请求上下文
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

/// 节点的请求上下文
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

    /// 最近一条消息及其结束原因
    pub fn last_message(&self) -> Option<(&Message, StopReason)> {
        self.entries
            .iter()
            .rev()
            .find_map(|context| match &context.data {
                Kind::Message { data, stop_reason } => Some((data, *stop_reason)),
                _ => None,
            })
    }

    /// 模型请求的历史投影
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
            // 上一个任务在进入下一个任务前已全部交付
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
            // 本轮没有新增缺口, 更早的轮次同理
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
        // 补在所属任务末尾, 保留后来轮次的顺序
        for entry in mem::take(&mut self.entries).into_iter().rev() {
            if let Some(results) = entry.parent_id.as_ref().and_then(|id| missing.remove(id)) {
                self.entries.extend(results.into_iter().rev());
            }
            self.entries.push(entry);
        }
        self.entries.reverse();
    }
}
