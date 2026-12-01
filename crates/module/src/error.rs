use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum ModError {
    #[error("cannot read the manifest at {path}: {error}")]
    ManifestIo {
        path: PathBuf,
        #[source]
        error: std::io::Error,
    },

    #[error("the manifest does not match its declared shape: {0}")]
    ManifestShape(String),

    #[error("field {field} is invalid: {reason}")]
    ManifestField { field: String, reason: String },

    #[error("cannot use {path}: {reason}")]
    Resource { path: String, reason: String },
}

pub type Result<T> = std::result::Result<T, ModError>;
