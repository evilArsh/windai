use crate::adapter::AdapterType;
use serde::Serialize;
use serde_json::{Map, Value};
use std::fmt;

#[derive(Clone, Serialize)]
pub struct Model {
    pub name: String,
    pub adapter: AdapterType,
    pub base_url: String,
    #[serde(skip)]
    pub api_key: String,
    /// 专属端点，缺省时用适配器的默认端点
    pub endpoint: Option<String>,
    pub config: Option<Map<String, Value>>,
    /// 改写请求的规则集
    /// 
    /// 值是规则操作组成的 JSON 数组,用于改写模型请求body.
    /// 详情参考 `wind_rule::RuleSet;`
    pub rule_str: Option<String>,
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
            rule_str: None,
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
            .field("rule_str", &self.rule_str)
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

#[cfg(test)]
mod tests {
    use super::Model;
    use crate::adapter::AdapterType;
    use serde_json::{Value, json};

    #[test]
    fn a_serialized_model_carries_every_field_except_the_api_key() {
        let model = Model {
            config: json!({"stream": true}).as_object().cloned(),
            rule_str: Some(r#"[{"type": "remove", "path": "reasoning_content"}]"#.into()),
            ..Model::new(
                "deepseek-chat",
                AdapterType::OpenAICompletion,
                "https://api.deepseek.com",
                "sk-secret",
            )
        };
        let value = serde_json::to_value(&model).expect("serialize the model");
        assert_eq!(value["name"], json!("deepseek-chat"));
        assert_eq!(value["adapter"], json!("openai_completion"));
        assert_eq!(value["base_url"], json!("https://api.deepseek.com"));
        assert_eq!(value["endpoint"], Value::Null);
        assert_eq!(value["config"], json!({"stream": true}));
        assert!(value["rule_str"].is_string());
        assert!(value.get("api_key").is_none());
    }

    #[test]
    fn a_new_model_carries_no_rules() {
        let model = Model::new("m", AdapterType::OpenAIResponses, "http://localhost", "key");
        assert!(model.rule_str.is_none());
    }
}
