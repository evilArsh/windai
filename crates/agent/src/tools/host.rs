use super::ToolCapabilities;
use crate::context::Contexts;
use futures::stream::{self, BoxStream};
use schemars::{JsonSchema, Schema, schema_for};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
pub use tools_macros::tool_host;

pub const BUILTIN_SOURCE: &str = "_builtin";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("denied: {0}")]
    Denied(String),
    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, ToolError>;

pub struct CallCtx {
    /// Completed parent turns, present only when `fork` is enabled
    pub contexts: Option<Arc<Contexts>>,
    pub node: i64,
    pub call_id: String,
    pub cancel: CancellationToken,
    pub deadline: Instant,
}

pub struct ToolRequest {
    pub source: String,
    pub server_name: String,
    pub tool_name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolProgress {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolDelta {
    Stdout { text: String },
    Stderr { text: String },
    Text { text: String },
    Progress(ToolProgress),
}

#[derive(Debug, PartialEq)]
pub enum ToolChunk {
    Delta(ToolDelta),
    Finish(Value),
}

/// Zero or more `Delta` items followed by a single `Finish` or error
pub type ToolStream<'a> = BoxStream<'a, Result<ToolChunk>>;

pub fn once<'a>(future: impl Future<Output = Result<Value>> + Send + 'a) -> ToolStream<'a> {
    Box::pin(stream::once(
        async move { future.await.map(ToolChunk::Finish) },
    ))
}

pub trait ToolHost: Send + Sync {
    fn source(&self) -> &str;
    fn list_tools(&self) -> Vec<Tool>;
    fn timeout(&self, _request: &ToolRequest) -> Duration {
        DEFAULT_TIMEOUT
    }
    fn call(&self, request: ToolRequest, ctx: CallCtx) -> ToolStream<'_>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub source: String,
    pub server_name: String,
    pub tool_name: String,
    pub description: String,
    pub input: Option<Schema>,
    pub capabilities: ToolCapabilities,
}

impl Tool {
    pub fn matches(&self, source: &str, server_name: &str, tool_name: &str) -> bool {
        self.source == source && self.server_name == server_name && self.tool_name == tool_name
    }
}

#[doc(hidden)]
pub mod private {
    use super::*;

    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Empty {}

    pub fn schema<T: JsonSchema>() -> Schema {
        schema_for!(T)
    }

    pub fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
        serde_json::from_value(value)
            .map_err(|e| ToolError::Denied(format!("invalid tool arguments: {e}")))
    }

    pub fn rejected(error: ToolError) -> ToolStream<'static> {
        once(async { Err(error) })
    }
}
