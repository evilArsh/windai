use ai::{Message, Role};
use serde::{Deserialize, Serialize};
use std::mem;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Context {
    Message { data: Message },
    Prompt { data: Message },
}

impl Context {
    pub fn message(data: Message) -> Self {
        Self::Message { data }
    }

    pub fn prompt(data: Message) -> Self {
        Self::Prompt { data }
    }

    pub fn data(&self) -> &Message {
        match self {
            Self::Message { data } | Self::Prompt { data } => data,
        }
    }

    pub fn is_message(&self) -> bool {
        matches!(self, Self::Message { .. })
    }
}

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
        self.entries.iter().rev().find_map(|context| match context {
            Context::Message { data } => Some(data),
            Context::Prompt { .. } => None,
        })
    }

    /// 提示词并入其后第一条用户消息之前, 之后没有用户消息的提示词不渲染
    pub fn render(&self, task_pending: &[Context]) -> Vec<Message> {
        let mut messages = Vec::with_capacity(self.entries.len() + task_pending.len());
        let mut system = Vec::new();
        let mut user = Vec::new();
        for context in self.entries.iter().chain(task_pending) {
            match context {
                Context::Prompt { data } if data.role.is_user() => {
                    user.extend(data.content.to_vec())
                }
                Context::Prompt { data } => system.extend(data.content.to_vec()),
                Context::Message { data } if data.role.is_user() => {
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
                Context::Message { data } => messages.push(data.clone()),
            }
        }
        messages
    }
}
