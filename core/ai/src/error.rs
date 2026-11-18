use crate::adapter::AdapterType;

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("the provider response does not match its declared shape: {0}")]
    Shape(#[from] serde_json::Error),
    #[error("the provider reported a failure: {message}")]
    Refused {
        message: String,
        code: Option<String>,
    },
    #[error("unknown content type: {0}")]
    ContentType(String),
    #[error("adapter `{kind}` does not speak {want}")]
    Family {
        kind: AdapterType,
        want: &'static str,
    },
    #[error("invalid adapter type")]
    Kind(#[from] strum::ParseError),
    #[error("transfer failed: {0}")]
    Transfer(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("the provider answered {code}: {body}")]
    Status { code: u16, body: String },
    #[error("transfer failed: {0}")]
    Transport(String),
    #[error("the request url is invalid: {0}")]
    Url(#[from] url::ParseError),
    #[error(transparent)]
    Adapter(#[from] AdapterError),
}
