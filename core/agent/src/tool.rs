use crate::error::{CoreError, Result};
use builtin::Builtin;
use mcp::McpTool;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use wind_ai::{FunctionTool, Tools};

pub mod builtin;
pub mod mcp;

/// 工具名长度上限
const NAME_MAX: usize = 64;

/// 内部保留名, 不作为工具声明发送给模型
pub const ROUTE_TOOL_CALL: &str = "wind_tool_call";
pub const ROUTE_MCP_CALL: &str = "wind_mcp_call";

/// 工具调用模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, strum::AsRefStr, strum::EnumString)]
#[strum(serialize_all = "snake_case")]
pub enum Mode {
    /// 结果在下一轮开始前等待
    #[default]
    Sync,
    /// 结果只进入后续输入
    Background,
}

/// 工具来源, 决定子节点执行什么
pub enum Source {
    /// LLM 路由
    Route(String),
    /// 进程内工具
    Builtin(Arc<dyn Builtin>),
    /// 外部 MCP 服务工具
    Mcp { server: String, tool: String },
}

/// 一个工具的声明与派发依据
pub struct Spec {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Option<Value>,
    pub strict: Option<bool>,
    /// 模型未指定时的调用模式
    pub mode: Mode,
    pub source: Source,
}

impl Spec {
    pub fn builtin(builtin: Arc<dyn Builtin>) -> Self {
        let name = builtin.name().to_string();
        Self {
            name,
            description: builtin.description().map(str::to_string),
            parameters: builtin.parameters(),
            strict: None,
            mode: builtin.mode(),
            source: Source::Builtin(builtin),
        }
    }

    pub fn mcp(tool: McpTool, mode: Mode) -> Self {
        Self {
            name: tool.exposed_name(),
            description: tool.description,
            parameters: tool.parameters,
            strict: None,
            mode,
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
            parameters: self.parameters.clone(),
            strict: self.strict,
        })
    }

    /// 取出参数中的调用模式, 该字段不进入工具实现
    pub fn take_mode(&self, arguments: &mut Value) -> Mode {
        let Some(object) = arguments.as_object_mut() else {
            return self.mode;
        };
        let Some(value) = object.remove("mode") else {
            return self.mode;
        };
        let Some(mode) = value.as_str().and_then(|text| text.parse::<Mode>().ok()) else {
            object.insert("mode".to_string(), value);
            return self.mode;
        };
        mode
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// 已注册工具, 名字唯一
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
