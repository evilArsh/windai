//! DeepSeek 文件文字识别 API 数据结构
#![allow(dead_code)]

use crate::message::Usage;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::AsRefStr,
    strum::EnumString,
    strum::Display,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum DsOcrPurpose {
    TextRecognition,
    RichLayoutRecognition,
}

/// 待识别的文件
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsOcrFile {
    /// 文件名，格式按内容判断
    pub name: String,
    pub content: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsOcrRequest {
    pub file: DsOcrFile,
    pub purpose: DsOcrPurpose,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DsOcrPage {
    pub index: u32,
    pub text: String,
    /// 输出达到上限，该页文本不完整
    pub truncated: bool,
}

/// 一次识别的全部页
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DsOcrDocument {
    pub id: String,
    pub created: i64,
    pub purpose: DsOcrPurpose,
    pub pages: Vec<DsOcrPage>,
    pub usage: Usage,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DsOcrResult {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub purpose: DsOcrPurpose,
    pub page_count: u32,
    pub pages: Vec<DsOcrResultPage>,
    pub usage: DsOcrUsage,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DsOcrResultPage {
    pub index: u32,
    pub text: String,
    pub finish_reason: DsFinishReason,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DsFinishReason {
    Stop,
    Length,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DsOcrUsage {
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub total_tokens: i32,
}

#[derive(Debug, Deserialize)]
pub struct DsOcrErrorBody {
    pub error: DsOcrError,
}

#[derive(Debug, Deserialize)]
pub struct DsOcrError {
    pub message: String,
    pub r#type: Option<String>,
    pub param: Option<Value>,
    pub code: Option<String>,
}
