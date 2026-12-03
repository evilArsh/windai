use crate::tools::Tool;
use ai::{Content, Model};
use serde_json::Value;

pub(crate) const SOURCE: &str = "agent_model";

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
