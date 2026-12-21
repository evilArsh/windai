use agent::context::ModelId;
use agent::error::CoreError;
use module::Error as ModuleError;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum TopicError {
    #[error(transparent)]
    Mod(#[from] ModuleError),

    #[error(transparent)]
    Agent(#[from] CoreError),

    #[error("cannot use {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("the record in {path} does not match its shape: {source}")]
    Shape {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("the topic file at {path} is invalid: {reason}")]
    TopicFile { path: PathBuf, reason: String },

    #[error("unknown mod {0}")]
    UnknownMod(String),

    #[error("unknown model {0:?}")]
    UnknownModel(ModelId),

    #[error("the session {0} is not open")]
    MissingSession(String),

    #[error("cannot close the calling session or a session with active tasks")]
    ActiveSession,

    #[error("invalid topic or session id: {0:?}")]
    InvalidId(String),

    #[error("the topic {0} is already open")]
    AlreadyOpen(String),

    #[error("the topic or allocator is closed")]
    Closed,

    #[error("task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}

pub type Result<T> = std::result::Result<T, TopicError>;

pub(crate) fn io(path: &Path, source: std::io::Error) -> TopicError {
    TopicError::Io {
        path: path.to_path_buf(),
        source,
    }
}
