use schemars::{Schema, generate::SchemaSettings};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
pub struct Usage {
    /// Total input tokens, including cached tokens
    pub input_tokens: i32,
    /// Total output tokens, including reasoning tokens
    pub output_tokens: i32,
    /// Input tokens served from the cache
    pub cached_input_tokens: Option<i32>,
    /// Input tokens written to the cache
    pub cache_write_tokens: Option<i32>,
}

#[derive(
    Debug,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Clone,
    Copy,
    strum::AsRefStr,
    strum::EnumString,
    strum::Display,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
    Developer,
}

impl Role {
    pub fn is_system(self) -> bool {
        matches!(self, Self::System)
    }
    pub fn is_user(self) -> bool {
        matches!(self, Self::User)
    }
    pub fn is_assistant(self) -> bool {
        matches!(self, Self::Assistant)
    }
    pub fn is_tool(self) -> bool {
        matches!(self, Self::Tool)
    }
    pub fn is_developer(self) -> bool {
        matches!(self, Self::Developer)
    }
}

/// The kind tag selects how the receiving model interprets this content block
#[derive(
    Debug, Clone, PartialEq, Serialize, Deserialize, strum::AsRefStr, schemars::JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Content {
    /// Model reasoning.
    #[schemars(skip)]
    Reasoning {
        /// Reasoning text.
        content: String,
        /// Provider-issued reasoning signature; omitted when absent.
        signature: Option<String>,
    },
    /// Send instructions or other text to the model
    Text {
        /// Delegated calls join multiple text blocks with a blank line between them
        content: String,
    },
    /// Attach an inline image
    Image {
        /// Base64 image data. Paths and URLs are unsupported
        content: String,
    },
    /// Attach a document using source or content. OCR requires source
    File {
        /// Absolute local path, or an HTTP(S) URL for OCR. Maximum file size is 100 MiB
        source: Option<String>,
        /// Inline base64 file data for models that accept attachments
        content: Option<String>,
        /// Place additional file properties directly on this block
        #[serde(flatten)]
        extra: Option<Map<String, Value>>,
    },
    /// Attach an inline audio recording
    Audio {
        /// Base64 audio data without a data URL header
        content: String,
        /// Encoding of the audio bytes, such as wav or mp3
        format: Option<String>,
        /// Optional text transcription of the recording
        transcript: Option<String>,
        /// Place additional audio properties directly on this block
        #[serde(flatten)]
        extra: Option<Map<String, Value>>,
    },
    /// Tool call request.
    #[schemars(skip)]
    ToolCallReq {
        /// Call identifier; matches `call_id` of the corresponding tool result.
        call_id: String,
        /// Name of the tool being called.
        call_name: String,
        /// JSON-encoded argument string.
        call_arguments: Option<String>,
    },
    /// Tool call result.
    #[schemars(skip)]
    ToolCallRes {
        /// Call identifier of the corresponding tool request.
        call_id: String,
        /// Tool result as a JSON value.
        content: Value,
    },
}

impl Content {
    #[inline]
    pub fn new_text(content: impl Into<String>) -> Self {
        Self::Text {
            content: content.into(),
        }
    }

    #[inline]
    pub fn new_image(content: impl Into<String>) -> Self {
        Self::Image {
            content: content.into(),
        }
    }

    #[inline]
    pub fn new_file(content: impl Into<String>, extra: Option<Map<String, Value>>) -> Self {
        Self::File {
            source: None,
            content: Some(content.into()),
            extra,
        }
    }

    #[inline]
    pub fn new_file_source(source: impl Into<String>) -> Self {
        Self::File {
            source: Some(source.into()),
            content: None,
            extra: None,
        }
    }

    #[inline]
    pub fn new_audio(content: impl Into<String>, format: impl Into<String>) -> Self {
        Self::Audio {
            content: content.into(),
            format: Some(format.into()),
            transcript: None,
            extra: None,
        }
    }

    #[inline]
    pub fn new_tool_result(call_id: impl Into<String>, content: Value) -> Self {
        Self::ToolCallRes {
            call_id: call_id.into(),
            content,
        }
    }

    #[inline]
    pub fn new_tool_req(
        call_id: impl Into<String>,
        call_name: impl Into<String>,
        call_arguments: Option<impl Into<String>>,
    ) -> Self {
        Self::ToolCallReq {
            call_id: call_id.into(),
            call_name: call_name.into(),
            call_arguments: call_arguments.map(Into::into),
        }
    }

    pub fn input_schema() -> Schema {
        SchemaSettings::default()
            .with(|settings| settings.inline_subschemas = true)
            .into_generator()
            .into_root_schema_for::<Vec<Self>>()
    }
}

impl fmt::Display for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Content::Text { content } = self {
            return f.write_str(content);
        }
        let json = serde_json::to_string(self).map_err(|_| fmt::Error)?;
        f.write_str(&json)
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let json = serde_json::to_string(self).map_err(|_| fmt::Error)?;
        f.write_str(&json)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Content>,
    #[serde(flatten)]
    pub meta: Meta,
}

impl Message {
    pub fn new(role: Role, content: Vec<Content>) -> Self {
        Self {
            role,
            content,
            meta: Meta::default(),
        }
    }

    pub fn push(&mut self, content: Content) {
        self.content.push(content);
    }

    pub fn to_text_content(self, new_role: Role) -> Self {
        let text = self
            .content
            .iter()
            .map(|content| content.to_string())
            .collect::<Vec<_>>()
            .join("\n\n");
        Self {
            role: new_role,
            content: vec![Content::new_text(text)],
            meta: self.meta,
        }
    }

    pub fn to_text(self) -> String {
        self.content
            .iter()
            .map(|content| content.to_string())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Meta {
    pub created_at: Option<i64>,
    pub usage: Option<Usage>,
}

impl Meta {
    pub fn merge(&mut self, other: Meta) {
        if other.created_at.is_some() {
            self.created_at = other.created_at;
        }
        if other.usage.is_some() {
            self.usage = other.usage;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.created_at.is_none() && self.usage.is_none()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Delta {
    pub parts: Vec<(i32, Content)>,
    pub meta: Meta,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty() && self.meta.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::Content;
    use serde_json::Value;

    #[test]
    fn input_schema_keeps_only_input_kinds() {
        let schema = Content::input_schema();
        let variants = schema
            .as_object()
            .and_then(|root| root.get("items"))
            .and_then(|items| items.get("oneOf"))
            .and_then(Value::as_array)
            .expect("items.oneOf");
        let kinds = variants
            .iter()
            .filter_map(|variant| variant.pointer("/properties/kind/const"))
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert_eq!(kinds, ["text", "image", "file", "audio"]);
    }
}
