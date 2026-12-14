use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

mod builtin;
mod connector;
mod error;
mod registry;
mod runner;

pub use connector::{CallEvent, CallOutcome, ToolDescriptor};
pub use error::{McpError, Result};
pub use registry::{BoundTool, McpEvent, RegistryHandle, ServiceState};

/// Connection settings for an MCP server
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpConfig {
    /// Communicate with a child process over stdin and stdout
    Stdio {
        /// The command must be an absolute path if it contains a path separator
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        /// Absolute path to the child process's working directory
        cwd: PathBuf,
    },
    /// Connect to a remote MCP server over Streamable HTTP
    StreamableHttp { url: String },
}

pub const BUILTIN_SOURCE: &str = "_builtin";

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct ServerId {
    pub source: String,
    pub name: String,
}

impl ServerId {
    pub fn new(source: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            name: name.into(),
        }
    }
}

/// A named MCP server and its connection settings
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpDefinition {
    pub source: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub config: McpConfig,
}

#[derive(Clone)]
pub struct McpOptions {
    /// Applies separately to the handshake and each tool listing
    pub connect_timeout: Duration,
}

impl Default for McpOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(30),
        }
    }
}

pub fn init(options: McpOptions) -> RegistryHandle {
    init_observed(options, |_| {})
}

pub fn init_observed(
    options: McpOptions,
    observe: impl Fn(McpEvent) + Send + Sync + 'static,
) -> RegistryHandle {
    RegistryHandle::spawn(options, Arc::new(observe))
}
