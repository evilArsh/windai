#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("cannot connect: {0}")]
    Connect(String),
    #[error("the operation timed out")]
    Timeout,
    #[error("the operation was cancelled")]
    Cancelled,
    #[error("service error: {0}")]
    Service(String),
    #[error("the registry is shutting down")]
    ShuttingDown,
}

pub type Result<T> = std::result::Result<T, McpError>;
