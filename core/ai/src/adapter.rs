use super::error::{AdapterError, ProviderError};
use super::message::{Content, Delta, Message};
use super::model::Model;
use super::tool::Tools;
use super::vendors::deepseek_ocr::DeepSeekOcr;
use super::vendors::openai_completion::{self, OpenAICompletion};
use super::vendors::openai_responses::{self, OpenAIResponse};
use super::vendors::{FrameFn, stream};
use futures::Stream;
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

#[derive(Debug, Clone)]
pub enum Chunk {
    Delta(Delta),
    Full(Message),
    Done,
}

#[async_trait::async_trait]
pub trait ChatAdapter: Send + Sync {
    fn endpoint(&self) -> &'static str;
    fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<Value, AdapterError>;
    async fn send(&self, model: &Model, body: Value) -> Result<Message, AdapterError>;
    async fn send_stream(
        &self,
        model: &Model,
        body: Value,
    ) -> Result<impl Stream<Item = Result<Chunk, ProviderError>>, ProviderError>;
}

#[async_trait::async_trait]
pub trait OcrAdapter: Send + Sync {
    fn endpoint(&self) -> &'static str;
    async fn send(&self, model: &Model, content: &Content) -> Result<Message, ProviderError>;
}

pub enum Chat {
    Completion(OpenAICompletion),
    Response(OpenAIResponse),
}

#[async_trait::async_trait]
impl ChatAdapter for Chat {
    fn endpoint(&self) -> &'static str {
        match self {
            Self::Completion(adapter) => adapter.endpoint(),
            Self::Response(adapter) => adapter.endpoint(),
        }
    }

    fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<Value, AdapterError> {
        match self {
            Self::Completion(adapter) => adapter.body(model, contexts, tools),
            Self::Response(adapter) => adapter.body(model, contexts, tools),
        }
    }

    async fn send(&self, model: &Model, body: Value) -> Result<Message, AdapterError> {
        match self {
            Self::Completion(adapter) => adapter.send(model, body).await,
            Self::Response(adapter) => adapter.send(model, body).await,
        }
    }

    async fn send_stream(
        &self,
        model: &Model,
        body: Value,
    ) -> Result<impl Stream<Item = Result<Chunk, ProviderError>>, ProviderError> {
        let (endpoint, frame) = match self {
            Self::Completion(adapter) => {
                (adapter.endpoint(), openai_completion::chunk_of as FrameFn)
            }
            Self::Response(adapter) => (adapter.endpoint(), openai_responses::chunk_of as FrameFn),
        };
        stream(endpoint, model, &body, frame).await
    }
}

pub enum Ocr {
    DeepSeek(DeepSeekOcr),
}

#[async_trait::async_trait]
impl OcrAdapter for Ocr {
    fn endpoint(&self) -> &'static str {
        match self {
            Self::DeepSeek(adapter) => adapter.endpoint(),
        }
    }

    async fn send(&self, model: &Model, content: &Content) -> Result<Message, ProviderError> {
        match self {
            Self::DeepSeek(adapter) => adapter.send(model, content).await,
        }
    }
}

pub enum Adapter {
    Chat(Chat),
    Ocr(Ocr),
}

pub fn adapter_of(kind: AdapterType) -> Adapter {
    match kind {
        AdapterType::OpenAICompletion => Adapter::Chat(Chat::Completion(OpenAICompletion)),
        AdapterType::OpenAIResponse => Adapter::Chat(Chat::Response(OpenAIResponse)),
        AdapterType::DeepSeekOcr => Adapter::Ocr(Ocr::DeepSeek(DeepSeekOcr)),
    }
}

impl Adapter {
    pub fn into_chat(self) -> Option<Chat> {
        match self {
            Self::Chat(adapter) => Some(adapter),
            Self::Ocr(_) => None,
        }
    }

    pub fn into_ocr(self) -> Option<Ocr> {
        match self {
            Self::Ocr(adapter) => Some(adapter),
            Self::Chat(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AdapterType, OcrAdapter, adapter_of};
    use crate::adapter::ChatAdapter;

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
                .endpoint(),
            "/chat/completions"
        );
        assert_eq!(
            adapter_of(AdapterType::OpenAIResponse)
                .into_chat()
                .expect("chat")
                .endpoint(),
            "/responses"
        );
        assert_eq!(
            adapter_of(AdapterType::DeepSeekOcr)
                .into_ocr()
                .expect("ocr")
                .endpoint(),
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
