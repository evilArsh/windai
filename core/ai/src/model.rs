use crate::adapter::AdapterType;
use serde_json::{Map, Value};
use std::fmt;

#[derive(Clone)]
pub struct Model {
    pub name: String,
    pub adapter: AdapterType,
    pub base_url: String,
    pub api_key: String,
    /// 专属端点，缺省时用适配器的默认端点
    pub endpoint: Option<String>,
    pub config: Option<Map<String, Value>>,
}

impl Model {
    pub fn new(
        name: impl Into<String>,
        adapter: AdapterType,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            adapter,
            base_url: base_url.into(),
            api_key: api_key.into(),
            endpoint: None,
            config: None,
        }
    }
}

impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("name", &self.name)
            .field("adapter", &self.adapter)
            .field("base_url", &self.base_url)
            .field("api_key", &mask(&self.api_key))
            .field("endpoint", &self.endpoint)
            .field("config", &self.config)
            .finish()
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} [{}] {} key={}",
            self.name,
            self.adapter,
            self.base_url,
            mask(&self.api_key)
        )
    }
}

/// api_key 的等长掩码
fn mask(key: &str) -> String {
    "*".repeat(key.chars().count())
}
