use super::Result;
use futures::stream::{self, BoxStream};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
