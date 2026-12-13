use super::error::Result;
use super::tree::NodeId;
use ai::{Content, FunctionTool, Model, Tools};
use async_trait::async_trait;
use schemars::{Schema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::LazyLock;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use utils::name::is_name;

pub(crate) const MODEL_SOURCE: &str = "agent";
pub(crate) const MODEL_SERVER: &str = "model";

pub(crate) const NAME_MAX: usize = 64;

static COMMON_SCHEMA: LazyLock<Schema> = LazyLock::new(|| schema_for!(ToolArg));

static INPUT_SCHEMA: LazyLock<Schema> = LazyLock::new(Content::input_schema);

pub const SEPARATOR: &str = "_m_";

const DOT_ESCAPE: &str = "_d_";

pub(crate) fn escape(part: &str) -> String {
    part.replace('.', DOT_ESCAPE)
}

fn unescape(part: &str) -> String {
    part.replace(DOT_ESCAPE, ".")
}

pub struct CallCtx {
    pub node: NodeId,
    pub call_id: String,
    pub cancel: CancellationToken,
    pub deadline: Instant,
}

#[async_trait]
pub trait ToolHost: Send + Sync {
    fn source(&self) -> &str;
    fn list_tools(&self) -> Vec<Tool>;
    async fn call(
        &self,
        source: &str,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
        ctx: CallCtx,
    ) -> Result<Value>;
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ToolId {
    pub host_source: String,
    pub source: String,
    pub server_name: String,
    pub tool_name: String,
}

impl ToolId {
    pub fn model(source: &str, name: &str) -> Self {
        Self::new(MODEL_SOURCE, source, MODEL_SERVER, name)
    }

    pub fn new(host_source: &str, source: &str, server_name: &str, tool_name: &str) -> Self {
        Self {
            host_source: host_source.into(),
            source: source.into(),
            server_name: server_name.into(),
            tool_name: tool_name.into(),
        }
    }

    pub(crate) fn from_full_name(name: &str) -> Option<Self> {
        let parts: Vec<&str> = name.split(SEPARATOR).collect();
        let [host_source, source, server_name, tool_name] = parts.as_slice() else {
            return None;
        };
        if !parts.iter().all(|part| is_name(part)) {
            return None;
        }
        Some(Self::new(
            &unescape(host_source),
            &unescape(source),
            &unescape(server_name),
            &unescape(tool_name),
        ))
    }

    fn parts(&self) -> [&str; 4] {
        [
            &self.host_source,
            &self.source,
            &self.server_name,
            &self.tool_name,
        ]
    }

    pub(crate) fn prefix(&self) -> String {
        self.parts()[..3].join(SEPARATOR)
    }

    pub(crate) fn full_name(&self) -> String {
        self.parts().join(SEPARATOR)
    }

    pub fn valid(&self) -> bool {
        self.declared_name().is_some()
    }

    pub(crate) fn declared_name(&self) -> Option<String> {
        let parts: Vec<String> = self.parts().iter().map(|part| escape(part)).collect();
        let name = parts.join(SEPARATOR);
        if parts.iter().all(|part| is_name(part))
            && Self::from_full_name(&name).as_ref() == Some(self)
        {
            Some(name)
        } else {
            log::warn!("invalid or ambiguous tool name {self:?}, skipped");
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub source: String,
    pub server_name: String,
    pub tool_name: String,
    pub description: String,
    pub input: Option<Schema>,
    /// Whether the model may choose the run mode
    ///
    /// When enabled the call may run sync or in background, when disabled or unset it runs sync
    pub mode: bool,
    /// Whether the model may inherit the parent context
    ///
    /// When enabled the parent context may be copied, when disabled or unset it is not copied
    pub fork: bool,
    /// Whether the model may request approval for this call
    ///
    /// When enabled approval may be requested, when not requested or explicitly false the call runs directly
    pub approval: bool,
}

impl Tool {
    pub fn matches(&self, source: &str, server_name: &str, tool_name: &str) -> bool {
        self.source == source && self.server_name == server_name && self.tool_name == tool_name
    }
}

pub(crate) fn tool_of(model: &Model) -> Tool {
    let mut input = INPUT_SCHEMA.clone();
    input.insert("minItems".into(), Value::from(1));
    Tool {
        source: model.source.clone(),
        server_name: MODEL_SERVER.into(),
        tool_name: model.name.clone(),
        description: model.description.clone(),
        input: Some(input),
        mode: true,
        fork: true,
        approval: true,
    }
}

pub(crate) fn declaration(name: String, tool: &Tool) -> Tools {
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
    Tools::Function(FunctionTool {
        name,
        description: Some(tool.description.clone()),
        parameters: Some(schema.as_value().clone()),
    })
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
#[derive(Debug, Default, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolArg {
    /// Wait for the result (sync) or keep going and read the result in the future (background).
    #[serde(default)]
    #[schemars(with = "Mode")]
    pub mode: Option<Mode>,
    pub params: Value,
    /// Run the task on its own copy of the current conversation.
    #[serde(default)]
    #[schemars(with = "bool")]
    pub fork: Option<bool>,
    /// Set to true when this call needs human approval before execution; omit otherwise.
    #[serde(default)]
    #[schemars(with = "bool")]
    pub approval: Option<bool>,
}
