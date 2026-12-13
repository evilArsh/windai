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

pub use connector::{CallOutcome, ToolDescriptor};
pub use error::{McpError, Result};
pub use registry::{BoundTool, McpEvent, RegistryHandle, ServiceState};

/// 一个 MCP 服务的连接参数
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpConfig {
    /// 子进程通过标准输入输出通信
    Stdio {
        /// 含路径分隔符时必须是绝对路径
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        /// 子进程的工作目录，必须为绝对路径
        cwd: PathBuf,
    },
    /// 通过 Streamable HTTP 连接远端服务
    StreamableHttp { url: String },
}

pub const BUILTIN_SOURCE: &str = "_builtin";

/// 来源和服务名共同标识一个 MCP 注册项。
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

/// 一个具名的 MCP 服务声明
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
    /// 启动时建立连接与读取工具清单的上限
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
