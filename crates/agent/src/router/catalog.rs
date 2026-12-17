use super::{MODEL_SOURCE, Router, ToolId};
use ::tools::Capability;
use ai::{AdapterType, Tools};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::IntoEnumIterator;

/// Exact-match filters for model and tool entries
#[derive(Deserialize, Default, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CatalogQuery {
    /// Host name, such as "nodes" or "mcp". Use "agent" for models
    pub host_source: Option<String>,
    /// Mod name or "_builtin" for built-in tools
    pub source: Option<String>,
    /// Server name. Use "model" for callable models
    pub server_name: Option<String>,
    /// Tool or model name without the routing prefix
    pub tool_name: Option<String>,
    /// Include each matching entry's input schema
    pub include_schema: bool,
}

impl CatalogQuery {
    fn matches(&self, id: &ToolId) -> bool {
        self.host_source
            .as_ref()
            .is_none_or(|value| value == &id.host_source)
            && self.source.as_ref().is_none_or(|value| value == &id.source)
            && self
                .server_name
                .as_ref()
                .is_none_or(|value| value == &id.server_name)
            && self
                .tool_name
                .as_ref()
                .is_none_or(|value| value == &id.tool_name)
    }
}

#[derive(Debug, Serialize)]
pub struct CatalogEntry {
    #[serde(flatten)]
    pub id: ToolId,
    pub name: String,
    pub description: Option<String>,
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter: Option<AdapterType>,
}

#[derive(Debug, Serialize)]
pub struct Catalog {
    pub hosts: Vec<String>,
    pub models: Vec<CatalogEntry>,
    pub tools: Vec<CatalogEntry>,
}

impl Router {
    pub fn catalog(&self, query: &CatalogQuery) -> Catalog {
        let mut catalog = Catalog {
            hosts: self.tool_host.keys().cloned().collect(),
            models: Vec::new(),
            tools: Vec::new(),
        };
        let mut request = self.prepare_tools();
        for Tools::Function(tool) in request.declarations {
            let Some(declared) = request.entries.remove(&tool.name) else {
                continue;
            };
            if !query.matches(&declared.id) {
                continue;
            }
            let entry = CatalogEntry {
                name: tool.name,
                description: tool.description,
                capabilities: Capability::iter()
                    .filter(|&capability| declared.capabilities.contains(capability))
                    .map(|capability| capability.as_ref().to_owned())
                    .collect(),
                parameters: tool.parameters.filter(|_| query.include_schema),
                adapter: self
                    .models
                    .get(&declared.id)
                    .map(|registered| registered.model().adapter),
                id: declared.id,
            };
            if entry.id.host_source == MODEL_SOURCE {
                catalog.models.push(entry);
            } else {
                catalog.tools.push(entry);
            }
        }
        catalog
    }
}
