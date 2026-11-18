use crate::vendors::schema::deepseek_ocr::OcrDocument;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
pub struct Usage {
    /// 含缓存命中的输入
    pub input_tokens: i32,
    /// 含推理的输出
    pub output_tokens: i32,
    /// 命中缓存的输入
    pub cached_input_tokens: Option<i32>,
    /// 写入缓存的输入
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

#[derive(
    Debug, Clone, PartialEq, Serialize, Deserialize, strum::AsRefStr, schemars::JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Content {
    Reasoning {
        content: String,
        signature: Option<String>,
    },
    Text {
        content: String,
    },
    Image {
        content: String,
    },
    File {
        content: String,
    },
    Audio {
        content: String,
        format: Option<String>,
        transcript: Option<String>,
    },
    ToolCall {
        call_id: String,
        call_name: String,
        call_arguments: String,
    },
    ToolResult {
        call_id: String,
        content: Value,
    },
    DsOcr {
        document: OcrDocument,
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
    pub fn new_file(content: impl Into<String>) -> Self {
        Self::File {
            content: content.into(),
        }
    }

    #[inline]
    pub fn new_audio(content: impl Into<String>, format: impl Into<String>) -> Self {
        Self::Audio {
            content: content.into(),
            format: Some(format.into()),
            transcript: None,
        }
    }

    #[inline]
    pub fn new_tool_result(call_id: impl Into<String>, content: Value) -> Self {
        Self::ToolResult {
            call_id: call_id.into(),
            content,
        }
    }

    #[inline]
    pub fn new_ds_ocr(document: OcrDocument) -> Self {
        Self::DsOcr { document }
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
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
