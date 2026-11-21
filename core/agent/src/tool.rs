use crate::error::CoreError;
use crate::error::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use wind_ai::{FunctionTool, Tools};

pub const ROUTE_TOOL_CALL: &str = "wind_tool_call";
pub const ROUTE_MCP_CALL: &str = "wind_mcp_call";

const NAME_MAX: usize = 64;

/// 进程内工具
#[async_trait]
pub trait Builtin: Send + Sync {
    /// 工具名, 与路由名同一命名空间
    fn name(&self) -> &str;

    fn description(&self) -> Option<&str> {
        None
    }

    /// 参数 schema
    fn parameters(&self) -> Option<ToolSchema> {
        None
    }

    fn mode(&self) -> Mode {
        Mode::Sync
    }

    /// 返回值成为工具结果内容
    async fn call(&self, arguments: Value) -> Result<Value>;
}
/// todo:
/// 外部 MCP 服务暴露的一个工具
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub description: Option<String>,
    pub parameters: Option<ToolSchema>,
}

impl McpTool {
    /// 发送给模型的工具名
    pub fn exposed_name(&self) -> String {
        format!("{}__{}", self.server, self.name)
    }
}

/// tool_call schema
#[derive(Debug, Default, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ToolSchema {
    /// Tool running mode.
    ///
    /// If not specified, the tool supports any mode, and execution
    /// falls back to `Mode::Sync` by default.
    pub mode: Option<Mode>,

    /// Concrete execution parameters for the tool.
    pub params: Option<Value>,

    /// Whether to fork the parent agent's context.
    ///
    /// Defaults to `false` (no fork) when not specified.
    pub fork: Option<bool>,
}
/// Tool execution mode.
#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Default,
    strum::AsRefStr,
    strum::EnumString,
    schemars::JsonSchema,
)]
#[strum(serialize_all = "snake_case")]
pub enum Mode {
    /// Execute the tool call synchronously.
    #[default]
    Sync,
    /// Execute the tool call in the background (non-blocking).
    Background,
}

pub enum Source {
    /// 模型能力路由
    Route(String),
    /// 进程内工具
    Builtin(Arc<dyn Builtin>),
    /// 外部 MCP 服务工具
    Mcp { server: String, tool: String },
}

pub struct Spec {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Option<ToolSchema>,
    pub source: Source,
}

impl Spec {
    pub fn builtin(builtin: Arc<dyn Builtin>) -> Self {
        let name = builtin.name().to_string();
        Self {
            name,
            description: builtin.description().map(str::to_string),
            parameters: builtin.parameters(),
            source: Source::Builtin(builtin),
        }
    }

    pub fn mcp(tool: McpTool) -> Self {
        Self {
            name: tool.exposed_name(),
            description: tool.description,
            parameters: tool.parameters,
            source: Source::Mcp {
                server: tool.server,
                tool: tool.name,
            },
        }
    }

    pub fn declaration(&self) -> Tools {
        Tools::Function(FunctionTool {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self
                .parameters
                .as_ref()
                .and_then(|schema| serde_json::to_value(schema).ok()),
            strict: Some(true),
        })
    }
}

pub fn parse_arguments(arguments: Option<&str>) -> Result<ToolSchema> {
    let arguments =
        arguments.ok_or_else(|| CoreError::Internal("Missing tool call arguments".to_string()))?;

    if arguments.trim().is_empty() {
        return Err(CoreError::Internal("Empty tool call arguments".to_string()));
    }

    serde_json::from_str(arguments).map_err(|e| e.into())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[derive(Default)]
pub struct Catalog {
    specs: BTreeMap<String, Spec>,
}

impl Catalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, spec: Spec) -> Result<()> {
        if !valid_name(&spec.name) {
            return Err(CoreError::Denied(format!(
                "invalid tool name: {}",
                spec.name
            )));
        }
        if matches!(spec.name.as_str(), ROUTE_TOOL_CALL | ROUTE_MCP_CALL) {
            return Err(CoreError::Denied(format!(
                "reserved tool name: {}",
                spec.name
            )));
        }
        if self.specs.contains_key(&spec.name) {
            return Err(CoreError::ToolNameConflict {
                name: spec.name.clone(),
            });
        }
        self.specs.insert(spec.name.clone(), spec);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&Spec> {
        self.specs.get(name)
    }

    pub fn specs(&self) -> impl Iterator<Item = &Spec> {
        self.specs.values()
    }

    pub fn declarations(&self) -> Vec<Tools> {
        self.specs.values().map(Spec::declaration).collect()
    }
}
