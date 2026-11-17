use crate::adapter::AdapterType;

#[derive(Debug, Clone)]
pub struct ChatModel {
    pub name: String,
    pub adapter: AdapterType,
    /// 专属端点，缺省时用适配器的默认端点
    pub endpoint: Option<String>,
    pub config: Option<serde_json::Value>,
}
