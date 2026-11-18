use crate::adapter::AdapterType;
use serde_json::{Map, Value};

#[derive(Debug, Clone)]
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
