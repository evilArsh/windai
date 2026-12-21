use super::error::{AdapterError, ProviderError};
use super::eventsource::{Event, EventStreamError, Eventsource};
use super::message::{Delta, Message};
use super::model::Model;
use super::tool::Tools;
use super::vendors::deepseek_ocr::DeepSeekOcr;
use super::vendors::openai_completion::OpenAICompletion;
use super::vendors::openai_responses::OpenAIResponses;
use async_trait::async_trait;
use futures::StreamExt;
use futures::future::ready;
use futures::stream::{BoxStream, iter, once as once_ready};
use reqwest::RequestBuilder;
use reqwest::header;
use reqwest::multipart::Form;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Display;
use std::sync::Arc;
use utils::client;

/// Select the request and response format supported by the provider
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
    strum::VariantArray,
    strum::Display,
    schemars::JsonSchema,
)]
pub enum AdapterType {
    /// Send chat messages through the OpenAI Chat Completions API
    #[serde(rename = "openai_completion")]
    #[strum(serialize = "openai_completion")]
    OpenAICompletion,

    /// Send input items through the OpenAI Responses API
    #[serde(rename = "openai_responses")]
    #[strum(serialize = "openai_responses")]
    OpenAIResponses,

    /// Extract text or layout from a document using DeepSeek OCR
    #[serde(rename = "deepseek_ocr")]
    #[strum(serialize = "deepseek_ocr")]
    DeepSeekOcr,
}

impl AdapterType {
    pub fn is_llm(self) -> bool {
        matches!(self, Self::OpenAICompletion | Self::OpenAIResponses)
    }
    pub fn is_ocr(self) -> bool {
        matches!(self, Self::DeepSeekOcr)
    }
}

#[derive(Debug, Clone)]
pub enum Chunk {
    Delta(Delta),
    Full(Message),
    Done,
}

pub type ResponseFn = fn(&[u8]) -> Result<Message, AdapterError>;
pub type FrameFn = fn(&Event) -> Result<Option<Delta>, AdapterError>;

pub enum Body {
    Json(Value),
    Multipart(Form),
}

#[async_trait]
pub trait Adapter: Send + Sync {
    fn kind(&self) -> AdapterType;

    fn default_endpoint(&self) -> &'static str;

    async fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<Body, AdapterError>;

    fn response(&self) -> ResponseFn;

    fn frame(&self) -> Option<FrameFn>;
}

pub async fn once<A: Adapter + ?Sized>(
    adapter: &A,
    model: &Model,
    mut body: Body,
) -> Result<Message, ProviderError> {
    // Request rules can disable streaming after the adapter has built the body.
    if let Body::Json(Value::Object(fields)) = &mut body {
        fields.remove("stream_options");
    }
    let url = url(adapter.default_endpoint(), model)?;
    let request = request_of(&url, model, body, "application/json")?;
    let data = exchange(request).await?;
    Ok((adapter.response())(&data)?)
}

pub async fn once_stream<A: Adapter + ?Sized>(
    adapter: &A,
    model: &Model,
    body: Body,
) -> Result<BoxStream<'static, Result<Chunk, ProviderError>>, ProviderError> {
    let Some(frame) = adapter.frame() else {
        return Err(AdapterError::Unsupported(format!("{} cannot stream", adapter.kind())).into());
    };
    let url = url(adapter.default_endpoint(), model)?;
    let request = request_of(&url, model, body, "text/event-stream")?;
    let response = request
        .send()
        .await
        .map_err(|error| ProviderError::Transport(error.to_string()))?;
    let response = client::ensure_success(response).await.map_err(status)?;
    let events = response.bytes_stream().eventsource();
    Ok(events
        .flat_map(move |event| iter(chunk_of_event(event, frame)))
        // The SSE parser filters out `[DONE]` before it reaches the adapter
        .chain(once_ready(ready(Ok(Chunk::Done))))
        .boxed())
}

fn url(endpoint: &str, model: &Model) -> Result<String, ProviderError> {
    let path = model
        .endpoint
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(endpoint);
    Ok(client::endpoint_url(&model.base_url, path)?)
}

fn status(error: client::StatusError) -> ProviderError {
    ProviderError::Status {
        code: error.code,
        body: error.body,
    }
}

fn request_of(
    url: &str,
    model: &Model,
    body: Body,
    accept: &str,
) -> Result<RequestBuilder, ProviderError> {
    let request = client::post(url, &model.api_key)
        .map_err(|error| ProviderError::Transport(error.to_string()))?
        .header(header::ACCEPT, accept);
    Ok(match body {
        Body::Json(value) => request.json(&value),
        Body::Multipart(form) => request.multipart(form),
    })
}

async fn exchange(request: RequestBuilder) -> Result<Vec<u8>, ProviderError> {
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

pub fn adapter_of(kind: AdapterType) -> Arc<dyn Adapter> {
    match kind {
        AdapterType::OpenAICompletion => Arc::new(OpenAICompletion),
        AdapterType::OpenAIResponses => Arc::new(OpenAIResponses),
        AdapterType::DeepSeekOcr => Arc::new(DeepSeekOcr),
    }
}
