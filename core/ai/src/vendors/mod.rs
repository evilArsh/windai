use super::adapter::Chunk;
use super::client;
use super::error::{AdapterError, ProviderError};
use super::eventsource::{Event, EventStreamError, Eventsource};
use super::message::Delta;
use super::model::Model;
use futures::Stream;
use futures::StreamExt;
use futures::future::ready;
use futures::stream::{iter, once as once_ready};
use reqwest::Response;
use reqwest::header;
use serde::Serialize;
use serde_json::{Map, Value};
use std::fmt::Display;

pub mod deepseek_ocr;
pub mod openai_completion;
pub mod openai_responses;

pub(crate) mod schema;

pub(crate) type FrameFn = fn(&Event) -> Result<Option<Delta>, AdapterError>;

pub(crate) fn url(endpoint: &str, model: &Model) -> Result<String, ProviderError> {
    let path = model.endpoint.as_deref().unwrap_or(endpoint);
    Ok(client::endpoint_url(&model.base_url, path)?)
}

pub(crate) fn with_config(
    request: &impl Serialize,
    config: Option<&Map<String, Value>>,
) -> Result<Value, AdapterError> {
    let mut body = serde_json::to_value(request)?;
    if let (Some(body), Some(config)) = (body.as_object_mut(), config) {
        body.extend(
            config
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    Ok(body)
}

pub(crate) async fn once(
    endpoint: &str,
    model: &Model,
    body: &Value,
) -> Result<Vec<u8>, AdapterError> {
    let url = url(endpoint, model).map_err(transfer)?;
    let response = send(&url, model, body, "application/json")
        .await
        .map_err(transfer)?;
    response
        .bytes()
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(|error| AdapterError::Transfer(error.to_string()))
}

pub(crate) async fn stream(
    endpoint: &str,
    model: &Model,
    body: &Value,
    frame: FrameFn,
) -> Result<impl Stream<Item = Result<Chunk, ProviderError>> + use<>, ProviderError> {
    let url = url(endpoint, model)?;
    let response = send(&url, model, body, "text/event-stream").await?;
    let events = response.bytes_stream().eventsource();
    Ok(events
        .flat_map(move |event| iter(chunk_of_event(event, frame)))
        // `[DONE]` 不会成为一个事件，事件流的自然结束就是整条流的结束
        .chain(once_ready(ready(Ok(Chunk::Done)))))
}

async fn send(
    url: &str,
    model: &Model,
    body: &Value,
    accept: &str,
) -> Result<Response, ProviderError> {
    let response = client::post(url, &model.api_key)?
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::ACCEPT, accept)
        .json(body)
        .send()
        .await
        .map_err(|error| ProviderError::Transport(error.to_string()))?;
    client::ensure_success(response).await
}

fn transfer(error: ProviderError) -> AdapterError {
    match error {
        ProviderError::Adapter(error) => error,
        other => AdapterError::Transfer(other.to_string()),
    }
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
