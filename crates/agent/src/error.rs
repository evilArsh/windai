use ai::{AdapterError, ProviderError};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Adapter(#[from] AdapterError),

    #[error("{}", provider_message(.0))]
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

// Agent 的错误文本会写入会话日志，提供商返回的原文可能包含凭据
fn provider_message(error: &ProviderError) -> String {
    match error {
        ProviderError::Status { code, .. } => format!("model provider returned HTTP {code}"),
        ProviderError::Transport(_) => "model transport failed".into(),
        ProviderError::Adapter(AdapterError::Refused { .. }) => {
            "the provider reported a failure".into()
        }
        _ => error.to_string(),
    }
}

pub type Result<T> = std::result::Result<T, CoreError>;
