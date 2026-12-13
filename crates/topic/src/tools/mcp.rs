use agent::error::{CoreError, Result};
use agent::tools::{CallCtx, Tool, ToolHost};
use async_trait::async_trait;
use mcp::{CallOutcome, RegistryHandle};
use schemars::Schema;
use serde_json::Value;

pub struct Mcp(pub RegistryHandle);

#[async_trait]
impl ToolHost for Mcp {
    fn source(&self) -> &str {
        "mcp"
    }

    fn list_tools(&self) -> Vec<Tool> {
        self.0
            .list_tools()
            .into_iter()
            .filter_map(|entry| {
                let schema = Schema::try_from(entry.tool.input_schema).ok()?;
                Some(Tool {
                    source: entry.source,
                    server_name: entry.server,
                    tool_name: entry.tool.name,
                    description: entry.tool.description.unwrap_or_default(),
                    input: Some(schema),
                    mode: true,
                    fork: false,
                    approval: true,
                })
            })
            .collect()
    }

    async fn call(
        &self,
        source: &str,
        server_name: &str,
        name: &str,
        arguments: Value,
        ctx: CallCtx,
    ) -> Result<Value> {
        match self
            .0
            .call(
                source,
                server_name,
                name,
                arguments,
                ctx.cancel,
                ctx.deadline,
            )
            .await
        {
            CallOutcome::Ok(result) => Ok(result),
            CallOutcome::Failed(_) => Err(CoreError::Denied(format!(
                "MCP call failed: {source}/{server_name}/{name}"
            ))),
        }
    }
}
