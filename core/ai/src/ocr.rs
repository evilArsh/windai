//! 文件文字识别的一次请求与响应读取

use super::adapter::OcrAdapter;
use super::client;
use super::error::ProviderError;
use super::message::{Message, Usage};
use reqwest::header;
use serde::{Deserialize, Serialize};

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

pub async fn once(
    adapter: &dyn OcrAdapter,
    base_url: &str,
    endpoint: Option<&str>,
    api_key: &str,
    request: &OcrRequest,
) -> Result<Message, ProviderError> {
    let path = endpoint.unwrap_or_else(|| adapter.path());
    let url = client::endpoint_url(base_url, path)?;
    let response = client::post(&url, api_key)?
        .header(header::ACCEPT, "application/json")
        .multipart(adapter.build_request(request)?)
        .send()
        .await
        .map_err(|error| ProviderError::Transport(error.to_string()))?;
    let response = client::ensure_success(response).await?;
    let bytes = response
        .bytes()
        .await
        .map_err(|error| ProviderError::Transport(error.to_string()))?;
    Ok(adapter.parse_response(&bytes)?)
}
