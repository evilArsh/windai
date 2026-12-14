use reqwest::header;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use std::sync::OnceLock;
use std::time::Duration;
use url::{ParseError, Url};

/// Idle timeout per read, reset after each successful read
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

static HTTP_CLIENT: OnceLock<Client> = OnceLock::new();

pub fn create_new() -> Result<Client, reqwest::Error> {
    ClientBuilder::new().read_timeout(DEFAULT_TIMEOUT).build()
}

pub fn get() -> Result<Client, reqwest::Error> {
    if let Some(client) = HTTP_CLIENT.get() {
        return Ok(client.clone());
    }
    let client = create_new()?;
    Ok(HTTP_CLIENT.get_or_init(|| client).clone())
}

pub fn post(url: &str, api_key: &str) -> Result<RequestBuilder, reqwest::Error> {
    let client = get()?;
    Ok(client
        .post(url)
        .header(header::AUTHORIZATION, format!("Bearer {api_key}")))
}

pub async fn ensure_success(response: Response) -> Result<Response, StatusError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let code = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    Err(StatusError { code, body })
}

pub fn endpoint_url(base_url: &str, path: &str) -> Result<String, ParseError> {
    let base = base_url.trim_end_matches('/');
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    Ok(Url::parse(&format!("{base}{path}"))?.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the endpoint answered {code}: {body}")]
pub struct StatusError {
    pub code: u16,
    pub body: String,
}
