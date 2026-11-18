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
pub enum OcrPurpose {
    TextRecognition,
    RichLayoutRecognition,
}

/// 待识别的文件
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrFile {
    /// 文件名，格式按内容判断
    pub name: String,
    pub content: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrRequest {
    pub file: OcrFile,
    pub purpose: OcrPurpose,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OcrPage {
    pub index: u32,
    pub text: String,
    /// 输出达到上限，该页文本不完整
    pub truncated: bool,
}

/// 一次识别的全部页
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OcrDocument {
    pub id: String,
    pub created: i64,
    pub purpose: OcrPurpose,
    pub pages: Vec<OcrPage>,
    pub usage: Usage,
}

impl OcrDocument {
    pub fn text(&self) -> String {
        self.pages
            .iter()
            .map(|page| page.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OcrResult {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub purpose: OcrPurpose,
    pub page_count: u32,
    pub pages: Vec<OcrResultPage>,
    pub usage: OcrUsage,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OcrResultPage {
    pub index: u32,
    pub text: String,
    pub finish_reason: FinishReason,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FinishReason {
    Stop,
    Length,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OcrUsage {
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub total_tokens: i32,
}

#[derive(Debug, Deserialize)]
pub struct OcrErrorBody {
    pub error: OcrError,
}

#[derive(Debug, Deserialize)]
pub struct OcrError {
    pub message: String,
    pub r#type: Option<String>,
    pub param: Option<Value>,
    pub code: Option<String>,
}
