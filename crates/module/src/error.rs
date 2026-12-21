use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid mod name: {0}")]
    InvalidModName(String),
    #[error("invalid resource type: {0}")]
    InvalidResourceType(String),
    #[error("invalid resource identifier: {0}")]
    InvalidResourceId(String),
    #[error("path escapes mod root: {0}")]
    UnsafePath(PathBuf),
    #[error("mod root is not a directory: {0}")]
    NotDirectory(PathBuf),
    #[error("manifest validation failed: {0}")]
    Manifest(String),
    #[error("resource type is already registered: {0}")]
    DuplicateResourceType(crate::ResourceTypeId),
    #[error("resource root is already registered: {0}")]
    DuplicateResourceRoot(String),
    #[error("mod edit is invalid: {0}")]
    InvalidEdit(String),
    #[error("mod revision changed: expected {expected}, got {actual}")]
    StaleRevision { expected: String, actual: String },
    #[error("resource provider rejected candidate: {0}")]
    ResourceRejected(crate::ResourceTypeId),
}
pub type Result<T> = std::result::Result<T, Error>;
