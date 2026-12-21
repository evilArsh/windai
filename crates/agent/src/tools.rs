mod caller;
mod options;
pub use caller::AgentCaller;

use ::tools::{Tool, ToolCapabilities};
use ai::{Content, FunctionTool, Model, Tools};
pub use options::{CallOptions, Mode, ToolArg};
use schemars::Schema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use std::sync::LazyLock;
use utils::name::is_name;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SessionIdentity {
    pub topic_id: String,
    pub session_id: String,
}

pub const MODEL_SOURCE: &str = "agent";
pub(crate) const MODEL_SERVER: &str = "model";

pub(crate) const NAME_MAX: usize = 64;

static INPUT_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    let mut input = Content::input_schema();
    input.insert("minItems".into(), Value::from(1));
    input.insert(
        "description".into(),
        "Supply one or more content blocks for the delegated model's input message".into(),
    );
    input
});

pub const SEPARATOR: &str = "_m_";

const DOT_ESCAPE: &str = "_d_";

pub(crate) fn escape(part: &str) -> String {
    part.replace('.', DOT_ESCAPE)
}

fn unescape(part: &str) -> String {
    part.replace(DOT_ESCAPE, ".")
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ToolId {
    pub host_source: String,
    pub source: String,
    pub server_name: String,
    pub tool_name: String,
}

impl fmt::Display for ToolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.parts().map(escape).join(SEPARATOR))
    }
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

    pub fn is_model(&self) -> bool {
        self.host_source == MODEL_SOURCE
    }

    pub fn from_full_name(name: &str) -> Option<Self> {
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

    pub fn valid(&self) -> bool {
        self.declared_name().is_some()
    }

    pub(crate) fn declared_name(&self) -> Option<String> {
        let name = self.to_string();
        if Self::from_full_name(&name).as_ref() == Some(self) {
            Some(name)
        } else {
            log::warn!("invalid or ambiguous tool name {self:?}, skipped");
            None
        }
    }
}

pub(crate) fn tool_of(model: &Model) -> Tool {
    Tool {
        source: model.source.clone(),
        server_name: MODEL_SERVER.into(),
        tool_name: model.name.clone(),
        description: model.description.clone(),
        input: Some(INPUT_SCHEMA.clone()),
        capabilities: ToolCapabilities::MODEL,
    }
}

pub(crate) fn declaration(name: String, tool: &Tool) -> Tools {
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
    let mut schema = json!({
        "type": "object",
        "properties": { "params": params },
        "required": ["params"],
        "additionalProperties": false,
    });
    if tool.capabilities != ToolCapabilities::NONE {
        schema["properties"]["options"] = CallOptions::schema(tool.capabilities);
    }
    Tools::Function(FunctionTool {
        name,
        description: Some(tool.description.clone()),
        parameters: Some(schema),
    })
}
