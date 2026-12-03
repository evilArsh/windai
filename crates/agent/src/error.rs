use ai::AdapterError;
use ai::ProviderError;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Adapter(#[from] AdapterError),

    #[error(transparent)]
    Provider(#[from] ProviderError),

    #[error("tool name conflict: {name}")]
    ToolNameConflict { name: String },

    #[error("internal error: {0}")]
    Internal(String),

    #[error("denied: {0}")]
    Denied(String),

    #[error("agent is not running")]
    Closed,
}

pub type Result<T> = std::result::Result<T, CoreError>;
