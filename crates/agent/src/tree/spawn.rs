use crate::error::{CoreError, Result};
use crate::tools::{CallOptions, ToolId};
use ai::{Content, Message, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// A planned call with a prepared first message.
#[derive(Debug, Clone)]
pub struct Spawn {
    pub info: Arc<SpawnInfo>,
    pub input: Message,
}

/// Routing metadata retained on the node. The initial message owns the input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnInfo {
    pub tool: ToolId,
    pub call_id: Option<String>,
    pub options: CallOptions,
}

impl SpawnInfo {
    pub fn call_id(&self) -> Option<&str> {
        self.call_id.as_deref()
    }

    pub fn is_detached(&self) -> bool {
        self.options.mode.is_background()
    }
}

impl Spawn {
    pub fn new(
        tool: ToolId,
        call_id: impl Into<String>,
        params: Value,
        options: CallOptions,
    ) -> Result<Self> {
        let call_id = call_id.into();
        let input = if tool.is_model() {
            Message::new(Role::User, content_input(params)?)
        } else {
            let request =
                Content::new_tool_req(&call_id, tool.to_string(), Some(params.to_string()));
            Message::new(Role::Tool, vec![request])
        };
        Ok(Self {
            info: Arc::new(SpawnInfo {
                tool,
                call_id: Some(call_id),
                options,
            }),
            input,
        })
    }

    /// Read the arguments from this call's prepared message.
    pub fn params(&self) -> Option<Value> {
        if self.info.tool.is_model() {
            serde_json::to_value(&self.input.content).ok()
        } else {
            Self::tool_params(&self.input, self.info.call_id()?)
        }
    }

    pub(crate) fn tool_params(input: &Message, expected_id: &str) -> Option<Value> {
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
        if !input.role.is_tool() || call_id != expected_id {
            return None;
        }
        serde_json::from_str(args).ok()
    }
}

fn content_input(params: Value) -> Result<Vec<Content>> {
    let contents: Vec<Content> = serde_json::from_value(params)
        .map_err(|error| CoreError::Denied(format!("invalid tool params: {error}")))?;
    if contents.is_empty() {
        return Err(CoreError::Denied("tool params cannot be empty".into()));
    }
    let mut input = Vec::new();
    let mut texts = Vec::new();
    let mut text_index = None;
    for content in contents {
        match content {
            Content::Audio { .. } | Content::File { .. } | Content::Image { .. } => {
                input.push(content)
            }
            other => {
                text_index.get_or_insert(input.len());
                texts.push(other.to_string());
            }
        }
    }
    if let Some(index) = text_index {
        input.insert(index, Content::new_text(texts.join("\n\n")));
    }
    Ok(input)
}
