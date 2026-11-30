use super::error::ProviderError;
use reqwest::header;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use std::{sync::OnceLock, time::Duration};
use url::{ParseError, Url};

/// 单次读取的空闲上限，不限整段生成的时长
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

static HTTP_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();

pub fn create_new() -> Result<Client, String> {
    ClientBuilder::new()
        .read_timeout(DEFAULT_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())
}

pub fn get() -> Result<Client, String> {
    HTTP_CLIENT.get_or_init(create_new).clone()
}

pub(crate) fn post(url: &str, api_key: &str) -> Result<RequestBuilder, ProviderError> {
    let client = get().map_err(ProviderError::Transport)?;
    Ok(client
        .post(url)
        .header(header::AUTHORIZATION, format!("Bearer {api_key}")))
}

pub(crate) async fn ensure_success(response: Response) -> Result<Response, ProviderError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let code = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    Err(ProviderError::Status { code, body })
}

pub(crate) fn endpoint_url(base_url: &str, path: &str) -> Result<String, ParseError> {
    let base = base_url.trim_end_matches('/');
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    Ok(Url::parse(&format!("{base}{path}"))?.to_string())
}
