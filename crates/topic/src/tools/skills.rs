use super::descriptor;
use crate::source::Reader;
use agent::error::{CoreError, Result};
use agent::tools::{CallCtx, Tool, ToolHost};
use async_trait::async_trait;
use schemars::schema_for;
use serde::Deserialize;
use serde_json::{Value, json};

/// 列出当前主题已启用 mod 提供的技能
#[derive(Clone)]
pub struct Skills {
    tool: Tool,
    store: Reader,
}

impl Skills {
    pub fn new(store: Reader) -> Self {
        Self {
            tool: descriptor(
                "skills",
                "list",
                "List skills available in this topic.",
                schema_for!(ListArgs),
            ),
            store,
        }
    }
}

#[async_trait]
impl ToolHost for Skills {
    fn source(&self) -> &str {
        "skills"
    }

    fn list_tools(&self) -> Vec<Tool> {
        vec![self.tool.clone()]
    }

    async fn call(
        &self,
        source: &str,
        server_name: &str,
        name: &str,
        _arguments: Value,
        _ctx: CallCtx,
    ) -> Result<Value> {
        if !self.tool.matches(source, server_name, name) {
            return Err(CoreError::Denied(format!("unknown tool: {name}")));
        }
        let skills: Vec<Value> = self
            .store
            .snapshot()
            .modules()
            .flat_map(|(source, module)| {
                module.skills.iter().map(move |skill| {
                    json!({
                        "source": source,
                        "name": skill.name,
                        "description": skill.description,
                        "path": skill.path,
                    })
                })
            })
            .collect();
        Ok(json!({ "skills": skills }))
    }
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {}
