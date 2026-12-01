use super::error::{AdapterError, ProviderError};
use super::eventsource::{Event, EventStreamError, Eventsource};
use super::message::{Content, Delta, Message};
use super::model::Model;
use super::tool::Tools;
use super::vendors::deepseek_ocr::DeepSeekOcr;
use super::vendors::openai_completion::{self, OpenAICompletion};
use super::vendors::openai_responses::{self, OpenAIResponses};
use futures::Stream;
use futures::StreamExt;
use futures::future::ready;
use futures::stream::{iter, once as once_ready};
use reqwest::RequestBuilder;
use reqwest::header;
use reqwest::multipart::Form;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Display;
use utils::client;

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

    #[serde(rename = "openai_responses")]
    #[strum(serialize = "openai_responses")]
    OpenAIResponses,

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

pub(crate) type ResponseFn = fn(&[u8]) -> Result<Message, AdapterError>;
pub(crate) type FrameFn = fn(&Event) -> Result<Option<Delta>, AdapterError>;

pub(crate) enum Body {
    #[allow(dead_code)]
    Json(Value),
    Multipart(Form),
}

pub(crate) trait ChatAdapter: Send + Sync {
    fn default_endpoint(&self) -> &'static str;
    fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<Value, AdapterError>;
    fn response(&self) -> ResponseFn;
    fn frame(&self) -> FrameFn;
}

pub(crate) trait OcrAdapter: Send + Sync {
    fn default_endpoint(&self) -> &'static str;
    fn body(
        &self,
        model: &Model,
        content: &[Content],
    ) -> impl Future<Output = Result<Body, AdapterError>> + Send;
    fn response(&self) -> ResponseFn;
}

fn url(endpoint: &str, model: &Model) -> Result<String, ProviderError> {
    let path = model
        .endpoint
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(endpoint);
    Ok(client::endpoint_url(&model.base_url, path)?)
}

fn transfer(error: ProviderError) -> AdapterError {
    match error {
        ProviderError::Adapter(error) => error,
        other => AdapterError::Transfer(other.to_string()),
    }
}

fn status(error: client::StatusError) -> ProviderError {
    ProviderError::Status {
        code: error.code,
        body: error.body,
    }
}

fn json_request(
    url: &str,
    model: &Model,
    body: &Value,
    accept: &str,
) -> Result<RequestBuilder, ProviderError> {
    Ok(client::post(url, &model.api_key)
        .map_err(|error| ProviderError::Transport(error.to_string()))?
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::ACCEPT, accept)
        .json(body))
}

pub(crate) async fn exchange(request: RequestBuilder) -> Result<Vec<u8>, ProviderError> {
    let response = request
        .send()
        .await
        .map_err(|error| ProviderError::Transport(error.to_string()))?;
    let response = client::ensure_success(response).await.map_err(status)?;
    response
        .bytes()
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(|error| ProviderError::Transport(error.to_string()))
}

pub(crate) async fn once_chat<A: ChatAdapter + ?Sized>(
    adapter: &A,
    model: &Model,
    body: Value,
) -> Result<Message, AdapterError> {
    let url = url(adapter.default_endpoint(), model).map_err(transfer)?;
    let request = json_request(&url, model, &body, "application/json").map_err(transfer)?;
    let data = exchange(request).await.map_err(transfer)?;
    (adapter.response())(&data)
}

pub(crate) async fn once_chat_stream<A: ChatAdapter + ?Sized>(
    adapter: &A,
    model: &Model,
    body: Value,
) -> Result<impl Stream<Item = Result<Chunk, ProviderError>> + use<A>, ProviderError> {
    let url = url(adapter.default_endpoint(), model)?;
    let request = json_request(&url, model, &body, "text/event-stream")?;
    let response = request
        .send()
        .await
        .map_err(|error| ProviderError::Transport(error.to_string()))?;
    let response = client::ensure_success(response).await.map_err(status)?;
    let frame = adapter.frame();
    let events = response.bytes_stream().eventsource();
    Ok(events
        .flat_map(move |event| iter(chunk_of_event(event, frame)))
        // `[DONE]` 不会成为一个事件，事件流的自然结束就是整条流的结束
        .chain(once_ready(ready(Ok(Chunk::Done)))))
}

pub(crate) async fn once_ocr<A: OcrAdapter + ?Sized>(
    adapter: &A,
    model: &Model,
    content: &[Content],
) -> Result<Message, ProviderError> {
    let url = url(adapter.default_endpoint(), model)?;
    let request = client::post(&url, &model.api_key)
        .map_err(|error| ProviderError::Transport(error.to_string()))?
        .header(header::ACCEPT, "application/json");
    let request = match adapter.body(model, content).await? {
        Body::Json(value) => request.json(&value),
        Body::Multipart(form) => request.multipart(form),
    };
    Ok((adapter.response())(&exchange(request).await?)?)
}

fn chunk_of_event<E: Display>(
    event: Result<Event, EventStreamError<E>>,
    frame: FrameFn,
) -> Option<Result<Chunk, ProviderError>> {
    let event = match event {
        Ok(event) => event,
        Err(error) => return Some(Err(ProviderError::Transport(error.to_string()))),
    };
    match frame(&event) {
        Ok(Some(delta)) => Some(Ok(Chunk::Delta(delta))),
        Ok(None) => None,
        Err(error) => Some(Err(error.into())),
    }
}

#[derive(strum::AsRefStr, strum::Display)]
pub enum Chat {
    Completion(OpenAICompletion),
    Response(OpenAIResponses),
}

impl ChatAdapter for Chat {
    fn default_endpoint(&self) -> &'static str {
        match self {
            Self::Completion(adapter) => adapter.default_endpoint(),
            Self::Response(adapter) => adapter.default_endpoint(),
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

    fn response(&self) -> ResponseFn {
        match self {
            Self::Completion(adapter) => adapter.response(),
            Self::Response(adapter) => adapter.response(),
        }
    }

    fn frame(&self) -> FrameFn {
        match self {
            Self::Completion(_) => openai_completion::chunk_of,
            Self::Response(_) => openai_responses::chunk_of,
        }
    }
}

impl Chat {
    pub fn default_endpoint(&self) -> &'static str {
        ChatAdapter::default_endpoint(self)
    }

    pub fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<Value, AdapterError> {
        ChatAdapter::body(self, model, contexts, tools)
    }

    pub async fn once(&self, model: &Model, body: Value) -> Result<Message, AdapterError> {
        once_chat(self, model, body).await
    }

    pub async fn once_stream(
        &self,
        model: &Model,
        body: Value,
    ) -> Result<impl Stream<Item = Result<Chunk, ProviderError>> + use<>, ProviderError> {
        once_chat_stream(self, model, body).await
    }
}

#[derive(strum::AsRefStr, strum::Display)]
pub enum Ocr {
    DeepSeek(DeepSeekOcr),
}

impl OcrAdapter for Ocr {
    fn default_endpoint(&self) -> &'static str {
        match self {
            Self::DeepSeek(adapter) => adapter.default_endpoint(),
        }
    }

    async fn body(&self, model: &Model, content: &[Content]) -> Result<Body, AdapterError> {
        match self {
            Self::DeepSeek(adapter) => adapter.body(model, content).await,
        }
    }

    fn response(&self) -> ResponseFn {
        match self {
            Self::DeepSeek(adapter) => adapter.response(),
        }
    }
}

impl Ocr {
    pub fn default_endpoint(&self) -> &'static str {
        OcrAdapter::default_endpoint(self)
    }

    pub async fn once(&self, model: &Model, content: &[Content]) -> Result<Message, ProviderError> {
        once_ocr(self, model, content).await
    }
}

pub enum Adapter {
    Chat(Chat),
    Ocr(Ocr),
}

pub fn adapter_of(kind: AdapterType) -> Adapter {
    match kind {
        AdapterType::OpenAICompletion => Adapter::Chat(Chat::Completion(OpenAICompletion)),
        AdapterType::OpenAIResponses => Adapter::Chat(Chat::Response(OpenAIResponses)),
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
    use super::{AdapterType, adapter_of};

    #[test]
    fn an_adapter_type_parses_from_its_serialized_literal() {
        assert_eq!(
            "openai_completion".parse::<AdapterType>().expect("parse"),
            AdapterType::OpenAICompletion
        );
        assert_eq!(
            "openai_responses".parse::<AdapterType>().expect("parse"),
            AdapterType::OpenAIResponses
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
                .default_endpoint(),
            "/chat/completions"
        );
        assert_eq!(
            adapter_of(AdapterType::OpenAIResponses)
                .into_chat()
                .expect("chat")
                .default_endpoint(),
            "/responses"
        );
        assert_eq!(
            adapter_of(AdapterType::DeepSeekOcr)
                .into_ocr()
                .expect("ocr")
                .default_endpoint(),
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
