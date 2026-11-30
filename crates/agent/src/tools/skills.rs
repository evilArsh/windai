use super::{BuiltinContext, Factory, Tool, ToolHost};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use schemars::schema_for;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn factories() -> Vec<Factory> {
    vec![skills_factory]
}

fn skills_factory(context: &BuiltinContext) -> Arc<dyn ToolHost> {
    Arc::new(SkillsList::new(context.clone()))
}

#[derive(Clone)]
pub struct SkillsList {
    tool: Tool,
    context: BuiltinContext,
}

impl SkillsList {
    pub fn new(context: BuiltinContext) -> Self {
        Self {
            tool: Tool {
                name: "skills_list".into(),
                description: "List the skills provided by the loaded modules.".into(),
                input: Some(schema_for!(ListArgs)),
                mode: true,
                fork: false,
                approval: true,
            },
            context,
        }
    }
}

#[async_trait]
impl ToolHost for SkillsList {
    async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        self.tool.validate_call(name, &arguments)?;
        let _: ListArgs = serde_json::from_value(arguments)
            .map_err(|error| CoreError::Denied(format!("invalid tool arguments: {error}")))?;
        let skills = self
            .context
            .module()
            .map(|module| module.skills())
            .unwrap_or_default();
        Ok(json!({ "skills": skills }))
    }

    fn list_tools(&self) -> Vec<Tool> {
        vec![self.tool.clone()]
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        (self.tool.name == name).then_some(&self.tool)
    }
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {}
