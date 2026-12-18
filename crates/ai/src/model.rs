use crate::adapter::AdapterType;
use serde::Serialize;
use serde_json::{Map, Value};
use std::fmt;

#[derive(Clone, Serialize, PartialEq)]
pub struct Model {
    /// the source where this model from (.eg mod_a)
    pub source: String,
    /// Provider identifier shared by models across Mods. Empty when unspecified.
    pub provider: String,
    /// model's unique name
    pub name: String,
    pub description: String,
    pub adapter: AdapterType,
    pub base_url: String,
    #[serde(skip)]
    pub api_key: String,
    /// An absent or empty path selects the adapter's default endpoint
    pub endpoint: Option<String>,
    pub context_window: Option<String>,
    pub config: Option<Map<String, Value>>,
    /// JSON array of operations that rewrite the request body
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
