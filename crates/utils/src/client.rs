use reqwest::header;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use std::sync::OnceLock;
use std::time::Duration;
use url::{ParseError, Url};

/// Idle timeout per read, reset after each successful read
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

static HTTP_CLIENT: OnceLock<Client> = OnceLock::new();

pub fn builder() -> Result<ClientBuilder, reqwest::Error> {
    let builder = ClientBuilder::new();
    // Termux runs a standalone process without the JVM required by the Android verifier.
    #[cfg(target_os = "android")]
    let builder = {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| reqwest::Certificate::from_der(cert.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        builder.tls_certs_only(roots)
    };
    Ok(builder)
}

pub fn create_new() -> Result<Client, reqwest::Error> {
    builder()?.read_timeout(DEFAULT_TIMEOUT).build()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires HTTPS access to example.com"]
    async fn verifies_public_https_from_a_standalone_process() {
        get()
            .expect("build the HTTP client")
            .head("https://example.com/")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .expect("complete the TLS handshake without an Android application context");
    }
}
