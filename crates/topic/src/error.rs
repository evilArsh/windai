use agent::error::CoreError;
use module::ModError;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum TopicError {
    #[error(transparent)]
    Mod(#[from] ModError),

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

    #[error("the session {0} is not open")]
    MissingSession(String),

    #[error("the mod {0} is not installed")]
    MissingMod(String),
}

pub type Result<T> = std::result::Result<T, TopicError>;

pub(crate) fn io(path: &Path, source: std::io::Error) -> TopicError {
    TopicError::Io {
        path: path.to_path_buf(),
        source,
    }
}
