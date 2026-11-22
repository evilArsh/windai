use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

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
        /// 文件本地路径
        source: Option<String>,
        /// 文件数据 base64
        content: Option<String>,
        /// 额外内容
        #[serde(flatten)]
        extra: Option<Map<String, Value>>,
    },
    Audio {
        /// 文件本地路径
        source: Option<String>,
        /// 文件数据 base64
        content: String,
        format: Option<String>,
        transcript: Option<String>,
        /// 额外内容
        #[serde(flatten)]
        extra: Option<Map<String, Value>>,
    },
    ToolCallReq {
        call_id: String,
        call_name: String,
        call_arguments: Option<String>,
    },
    ToolCallRes {
        call_id: String,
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

    /// 由本地路径在请求构造时读取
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
            source: None,
            content: content.into(),
            format: Some(format.into()),
            transcript: None,
            extra: None,
        }
    }

    /// 由本地路径在请求构造时读取
    #[inline]
    pub fn new_audio_source(source: impl Into<String>) -> Self {
        Self::Audio {
            source: Some(source.into()),
            content: String::new(),
            format: None,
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

    /// 将所有 `content` 合并为一个 `vec![Content::Text(..)]` 文本数据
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

    /// 将所有 `content` 合并为纯文本数据
    pub fn to_text(self) -> String {
        self.content
            .iter()
            .map(|content| content.to_string())
            .collect::<Vec<_>>()
            .join("\n\n")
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
