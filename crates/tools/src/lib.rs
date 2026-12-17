mod capability;
mod context;
mod host;
mod result;
mod router;
mod stream;

pub use capability::{Capability, ToolCapabilities};
pub use context::{CallCtx, Extensions, FromCallCtx};
pub use host::{BUILTIN_SOURCE, DEFAULT_TIMEOUT, Result, Tool, ToolError, ToolHost, ToolRequest};
pub use result::IntoToolResult;
pub use router::{ToolHandler, ToolRoute, ToolRouter};
pub use stream::{ToolChunk, ToolDelta, ToolProgress, ToolStream, once};
pub use tools_macros::{tool, tool_handler, tool_router};

#[doc(hidden)]
pub mod private {
    use schemars::JsonSchema;
    use serde::Deserialize;

    /// Pass an empty object
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Empty {}
}
