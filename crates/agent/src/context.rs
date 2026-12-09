use crate::block::BlockDelta;
use crate::tree::{NodeId, Phase, Spawn};
use ai::{Message, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::mem;

/// 一条日志
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Context {
    /// 所属节点
    pub node: NodeId,
    /// 日志条目的唯一标识
    pub id: String,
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
    Error,
    Aborted,
}

impl StopReason {
    pub fn is_end(&self) -> bool {
        matches!(self, Self::End)
    }
}

impl Context {
    pub fn new(node: NodeId, data: Kind) -> Self {
        Self {
            node,
            id: nanoid::nanoid!(),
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
        Self::new(node, Kind::Message { data, stop_reason })
    }

    pub fn prompt(node: NodeId, data: Message) -> Self {
        Self::new(node, Kind::Prompt { data })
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
    pub fn persist(&self) -> bool {
        matches!(
            self.data,
            Kind::Spawn { .. } | Kind::Fork { .. } | Kind::Message { .. } | Kind::Prompt { .. }
        )
    }

    /// 是否属于节点的完整上下文
    pub fn facts(&self) -> bool {
        matches!(self.data, Kind::Message { .. } | Kind::Prompt { .. })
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

/// 节点的完整上下文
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

    pub fn push(&mut self, context: Context) {
        self.entries.push(context);
    }

    pub fn extend(&mut self, contexts: impl IntoIterator<Item = Context>) {
        self.entries.extend(contexts);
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
    pub fn render(&self) -> Vec<Message> {
        let mut messages = Vec::with_capacity(self.entries.len());
        let mut system = Vec::new();
        let mut user = Vec::new();
        for context in &self.entries {
            match &context.data {
                Kind::Prompt { data } if data.role.is_user() => user.extend(data.content.to_vec()),
                Kind::Prompt { data } => system.extend(data.content.to_vec()),
                Kind::Message { data, .. } if data.role.is_user() => {
                    if !system.is_empty() {
                        messages.push(Message::new(Role::System, mem::take(&mut system)));
                    }
                    let mut content = mem::take(&mut user);
                    content.extend(data.content.iter().cloned());
                    messages.push(Message {
                        role: Role::User,
                        content,
                        meta: data.meta.clone(),
                    });
                }
                Kind::Message { data, .. } => messages.push(data.clone()),
                Kind::Fork { .. }
                | Kind::Spawn { .. }
                | Kind::Approve { .. }
                | Kind::Select { .. }
                | Kind::Phase { .. }
                | Kind::Delta { .. }
                | Kind::Fault { .. } => {}
            }
        }
        messages
    }
}
