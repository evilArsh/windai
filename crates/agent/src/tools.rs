use super::error::{CoreError, Result};
use ai::{Content, FunctionTool, Model, Tools};
use async_trait::async_trait;
use schemars::{Schema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use std::sync::LazyLock;

pub(crate) const MODEL_SOURCE: &str = "agent_model";

const NAME_MAX: usize = 64;

static COMMON_SCHEMA: LazyLock<Schema> = LazyLock::new(|| schema_for!(ToolArg));

pub const SEPARATOR: &str = "_m_";

// pub struct CallCtx {
//     pub node: NodeId,
//     pub call_id: String,
//     pub cancel: CancellationToken,
//     pub deadline: Instant,
//     pub bus: Bus,          // emit / spawn / send / abort / query
// }
// async fn call(&self, tool: &str, args: Value, ctx: CallCtx) -> Result<Value>;

#[async_trait]
pub trait ToolHost: Send + Sync {
    fn source(&self) -> &str;
    fn list_tools(&self) -> Vec<Tool>;
    async fn call(&self, tool: &str, arguments: Value) -> Result<Value>;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ToolId<'a> {
    source: &'a str,
    name: &'a str,
}
impl<'a> ToolId<'a> {
    pub fn new(name: &'a str, source: &'a str) -> Self {
        Self { name, source }
    }
    pub fn from_name(name: &'a str) -> Option<Self> {
        let (source, name) = name.rsplit_once(SEPARATOR)?;
        Some(Self { name, source })
    }

    pub fn name(&self) -> &str {
        self.name
    }
    pub fn source(&self) -> &str {
        self.source
    }
    pub fn is_valid(&self) -> bool {
        self.name.len() <= NAME_MAX
            && Self::valid_component(self.name)
            && Self::valid_component(self.source)
    }

    fn valid_component(component: &str) -> bool {
        !component.is_empty()
            && component
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'-'))
    }

    pub fn unique_name(&self) -> Result<String> {
        if self.is_valid() {
            Ok(format!("{}{SEPARATOR}{}", self.source, self.name))
        } else {
            Err(CoreError::Denied(format!("invalid tool: {self}")))
        }
    }
}

impl fmt::Display for ToolId<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "name: {}, source: {}", self.name, self.source)
    }
}

#[derive(Clone)]
pub struct ModelTool {
    pub name: String,
    pub description: String,
    pub model: Model,
}

impl ModelTool {
    pub fn as_tool(&self) -> Tool {
        let mut input = Content::input_schema();
        input.insert("minItems".into(), Value::from(1));
        Tool {
            name: self.name.clone(),
            description: self.description.clone(),
            input: Some(input),
            mode: true,
            fork: true,
            approval: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub input: Option<Schema>,
    /// 是否允许模型选择运行模式
    ///
    /// 开启后可选择同步或后台执行，关闭或未指定时同步执行
    pub mode: bool,
    /// 是否允许模型选择继承父节点上下文
    ///
    /// 开启后可选择复制父节点上下文，关闭或未指定时不复制
    pub fork: bool,
    /// 是否允许模型根据上下文决定本次调用需要审批
    ///
    /// 开启后可请求人工审批，未请求或明确选择 false 时直接执行
    pub approval: bool,
}

pub fn declaration(source: &str, tools: &[Tool]) -> Vec<Tools> {
    tools
        .iter()
        .filter_map(|tool| {
            let id = ToolId::new(&tool.name, source);
            let name = match id.unique_name() {
                Ok(name) => name,
                Err(error) => {
                    log::warn!("{error}, declaration skipped");
                    return None;
                }
            };
            let mut schema = COMMON_SCHEMA.clone();
            if let Some(properties) = schema
                .pointer_mut("/properties")
                .and_then(Value::as_object_mut)
            {
                let params = match &tool.input {
                    Some(input) => {
                        let mut input = input.clone();
                        if let Some(object) = input.as_object_mut() {
                            object
                                .entry("$id")
                                .or_insert_with(|| json!("urn:windai:tool-input"));
                        }
                        input.to_value()
                    }
                    None => json!({}),
                };
                properties.insert("params".to_owned(), params);
                if !tool.mode {
                    properties.remove("mode");
                }
                if !tool.fork {
                    properties.remove("fork");
                }
                if !tool.approval {
                    properties.remove("approval");
                }
            }
            schema.insert("required".to_string(), json!(["params"]));
            Some(Tools::Function(FunctionTool {
                name,
                description: Some(tool.description.clone()),
                parameters: Some(schema.as_value().clone()),
            }))
        })
        .collect()
}

pub fn validate(name: &str, params: &Value, schema: Option<&Schema>) -> Result<()> {
    let Some(schema) = schema else {
        return Ok(());
    };
    jsonschema::validator_for(schema.as_value())
        .map_err(|error| CoreError::Denied(format!("invalid tool schema for {}: {error}", name)))?
        .validate(params)
        .map_err(|error| CoreError::Denied(format!("invalid tool params: {error}")))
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

/// Arguments of one tool call
#[derive(Debug, Default, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolArg {
    /// Wait for the result (sync) or keep going and read the result in the future (background).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Mode")]
    pub mode: Option<Mode>,
    pub params: Value,
    /// Run the task on its own copy of the current conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub fork: Option<bool>,
    /// Set to true when this call needs human approval before execution; omit otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub approval: Option<bool>,
}
