use crate::error::CoreError;
use crate::error::Result;
use async_trait::async_trait;
use schemars::{Schema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use wind_ai::{FunctionTool, Tools};

pub const ROUTE_TOOL_CALL: &str = "wind_tool_call";
pub const ROUTE_MCP_CALL: &str = "wind_mcp_call";

const NAME_MAX: usize = 64;

/// 进程内/MCP工具
#[async_trait]
pub trait ToolCaller: Send + Sync {
    /// 工具名, 与路由名同一命名空间
    fn name(&self) -> &str;

    fn description(&self) -> Option<&str> {
        None
    }

    /// 参数 schema
    fn parameters(&self) -> Option<Value> {
        None
    }

    /// 是否允许智能选择运行模式
    fn mode(&self) -> bool {
        true
    }

    /// 是否允许 fork 父 Agent 上下文
    fn fork(&self) -> bool {
        false
    }

    /// 返回值成为工具结果内容
    async fn call(&self, arguments: Value) -> Result<Value>;
}

/// Arguments of one tool call
#[derive(Debug, Default, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ToolArg {
    /// Wait for the result (sync) or keep going and read the result later (background).
    pub mode: Option<Mode>,
    pub params: Option<Value>,
    /// Run the task on its own copy of the current conversation.
    pub fork: Option<bool>,
}

/// How the tool call runs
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
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Execute the tool call synchronously.
    #[default]
    Sync,
    /// Execute the tool call in the background (non-blocking).
    Background,
}

impl Mode {
    pub fn is_sync(&self) -> bool {
        matches!(self, Mode::Sync)
    }

    pub fn is_background(&self) -> bool {
        matches!(self, Mode::Background)
    }
}

/// tool_call 参数 schema: params 携带输入 schema, mode/fork 按开关保留
pub fn arguments_schema(input: Option<Value>, mode: bool, fork: bool) -> Schema {
    let mut schema = schema_for!(ToolArg);
    if let Some(properties) = schema
        .pointer_mut("/properties")
        .and_then(Value::as_object_mut)
    {
        properties.insert(
            "params".to_string(),
            match input {
                Some(input) => input,
                None => json!({
                    "type": "string",
                    "description": "The task this tool should carry out, as text.",
                }),
            },
        );
        if !mode {
            properties.remove("mode");
        }
        if !fork {
            properties.remove("fork");
        }
    }
    schema.insert("required".to_string(), json!(["params"]));
    schema
}

pub enum Source {
    /// 模型能力路由
    Route(String),
    /// 进程内工具
    ToolCall(Arc<dyn ToolCaller>),
    /// 外部 MCP 服务工具
    /// (name,description,parameters)
    McpCall(Arc<dyn ToolCaller>),
}

pub struct Spec {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Option<Schema>,
    pub source: Source,
}

impl Spec {
    pub fn builtin(caller: Arc<dyn ToolCaller>) -> Self {
        Self::of(Source::ToolCall(Arc::clone(&caller)), caller.as_ref())
    }

    pub fn mcp(caller: Arc<dyn ToolCaller>) -> Self {
        Self::of(Source::McpCall(Arc::clone(&caller)), caller.as_ref())
    }

    fn of(source: Source, caller: &dyn ToolCaller) -> Self {
        Self {
            name: caller.name().to_string(),
            description: caller.description().map(str::to_string),
            parameters: Some(arguments_schema(
                caller.parameters(),
                caller.mode(),
                caller.fork(),
            )),
            source,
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
        })
    }
}

pub fn parse_arguments(arguments: Option<&str>) -> Result<ToolArg> {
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
