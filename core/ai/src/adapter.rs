use super::error::AdapterError;
use super::eventsource::Event;
use super::message::{Delta, Message};
use super::model::Model;
use super::ocr::OcrRequest;
use crate::tool::Tools;
use crate::vendors::{deepseek_ocr, openai_completion, openai_responses};
use reqwest::multipart::Form;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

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
pub enum AdapterType {
    #[serde(rename = "openai_completion")]
    #[strum(serialize = "openai_completion")]
    OpenAICompletion,

    #[serde(rename = "openai_response")]
    #[strum(serialize = "openai_response")]
    OpenAIResponse,

    #[serde(rename = "deepseek_ocr")]
    #[strum(serialize = "deepseek_ocr")]
    DeepSeekOcr,
}

pub trait ChatAdapter: Send + Sync {
    fn path(&self) -> &'static str;

    fn build_request(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<serde_json::Value, AdapterError>;

    fn parse_response(&self, data: &[u8]) -> Result<Message, AdapterError>;

    fn parse_stream_chunk(&self, event: &Event) -> Result<Option<Delta>, AdapterError>;
}

pub trait OcrAdapter: Send + Sync {
    fn path(&self) -> &'static str;

    fn build_request(&self, request: &OcrRequest) -> Result<Form, AdapterError>;

    fn parse_response(&self, data: &[u8]) -> Result<Message, AdapterError>;
}

pub enum Adapter {
    Chat(Box<dyn ChatAdapter>),
    Ocr(Box<dyn OcrAdapter>),
}

pub fn adapter_of(kind: AdapterType) -> Adapter {
    match kind {
        AdapterType::OpenAICompletion => {
            Adapter::Chat(Box::new(openai_completion::OpenAICompletion))
        }
        AdapterType::OpenAIResponse => Adapter::Chat(Box::new(openai_responses::OpenAIResponse)),
        AdapterType::DeepSeekOcr => Adapter::Ocr(Box::new(deepseek_ocr::DeepSeekOcr)),
    }
}

impl Adapter {
    pub fn into_chat(self) -> Option<Arc<dyn ChatAdapter>> {
        match self {
            Self::Chat(adapter) => Some(Arc::from(adapter)),
            Self::Ocr(_) => None,
        }
    }

    pub fn into_ocr(self) -> Option<Arc<dyn OcrAdapter>> {
        match self {
            Self::Ocr(adapter) => Some(Arc::from(adapter)),
            Self::Chat(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AdapterType, adapter_of};

    #[test]
    fn an_adapter_type_parses_from_its_serialized_literal() {
        assert_eq!(
            "openai_completion".parse::<AdapterType>().expect("parse"),
            AdapterType::OpenAICompletion
        );
        assert_eq!(
            "openai_response".parse::<AdapterType>().expect("parse"),
            AdapterType::OpenAIResponse
        );
        assert_eq!(
            "deepseek_ocr".parse::<AdapterType>().expect("parse"),
            AdapterType::DeepSeekOcr
        );
    }

    #[test]
    fn an_unknown_adapter_name_is_refused_rather_than_defaulted() {
        "openai-chat"
            .parse::<AdapterType>()
            .expect_err("reject the unknown name");
    }

    #[test]
    fn each_kind_resolves_to_its_own_path() {
        assert_eq!(
            adapter_of(AdapterType::OpenAICompletion)
                .into_chat()
                .expect("chat")
                .path(),
            "/chat/completions"
        );
        assert_eq!(
            adapter_of(AdapterType::OpenAIResponse)
                .into_chat()
                .expect("chat")
                .path(),
            "/responses"
        );
        assert_eq!(
            adapter_of(AdapterType::DeepSeekOcr)
                .into_ocr()
                .expect("ocr")
                .path(),
            "/v1/tools/ocr"
        );
    }

    #[test]
    fn a_kind_narrows_to_its_own_family_only() {
        assert!(
            adapter_of(AdapterType::OpenAICompletion)
                .into_ocr()
                .is_none()
        );
        assert!(adapter_of(AdapterType::DeepSeekOcr).into_chat().is_none());
    }
}
