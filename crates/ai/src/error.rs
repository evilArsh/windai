use crate::FileError;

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
    #[error("invalid adapter type")]
    Kind(#[from] strum::ParseError),
    #[error("transfer failed: {0}")]
    Transfer(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the file cannot be attached: {0}")]
    File(#[from] FileError),
    #[error("the endpoint cannot accept this content: {0}")]
    Unsupported(String),
    #[error("Unsupported adapter: {0}")]
    UnknownAdapter(String),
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
