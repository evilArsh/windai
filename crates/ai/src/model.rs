use crate::adapter::AdapterType;
use serde::Serialize;
use serde_json::{Map, Value};
use std::fmt;

/// Model settings available to request rewrite rules through $ctx
#[derive(Clone, Serialize, PartialEq, schemars::JsonSchema)]
pub struct Model {
    /// ID of the Mod that registered this model
    pub source: String,
    /// Provider ID shared by models using the same service
    pub provider: String,
    /// Local name used to address the model within its Mod
    pub name: String,
    /// Help text shown to callers choosing a model
    pub description: String,
    /// Protocol that determines the request body format
    pub adapter: AdapterType,
    /// Service URL before the endpoint path is appended
    pub base_url: String,
    #[serde(skip)]
    pub api_key: String,
    /// Path relative to the service URL. Null or an empty string selects the adapter default
    pub endpoint: Option<String>,
    /// Advertised token capacity as text, or null for OCR and unspecified limits
    pub context_window: Option<String>,
    /// Request settings available when building the rule context
    pub config: Option<Map<String, Value>>,
    /// Serialized JSON array of rewrite operations, or null when no rule is configured
    pub rule_str: Option<String>,
}

impl Model {
    pub fn new(
        source: impl Into<String>,
        provider: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        adapter: AdapterType,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            source: source.into(),
            provider: provider.into(),
            name: name.into(),
            description: description.into(),
            adapter,
            base_url: base_url.into(),
            api_key: api_key.into(),
            endpoint: None,
            context_window: None,
            config: None,
            rule_str: None,
        }
    }
}

impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("source", &self.source)
            .field("provider", &self.provider)
            .field("name", &self.name)
            .field("description", &self.description)
            .field("adapter", &self.adapter)
            .field("base_url", &self.base_url)
            .field("endpoint", &self.endpoint)
            .field("context_window", &self.context_window)
            .field("config", &self.config)
            .field("rule_str", &self.rule_str)
            .finish()
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [{}] {}", self.name, self.adapter, self.base_url,)
    }
}
