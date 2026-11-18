//! DeepSeek 文件文字识别 API 数据结构
#![allow(dead_code)]

use crate::ocr::OcrPurpose;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
