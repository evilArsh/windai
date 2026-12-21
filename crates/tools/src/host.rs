use super::router::{compile, validate};
use super::{CallCtx, ToolCapabilities, ToolStream};
use schemars::Schema;
use serde_json::Value;
use std::time::Duration;

pub const BUILTIN_SOURCE: &str = "_builtin";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, thiserror::Error)]
pub enum ToolError {
    #[error("denied: {0}")]
    Denied(String),
    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, ToolError>;

pub struct ToolRequest {
    pub source: String,
    pub server_name: String,
    pub tool_name: String,
    pub arguments: Value,
}

pub trait ToolHost: Send + Sync {
    fn source(&self) -> &str;
    fn instructions(&self) -> Option<&str> {
        None
    }
    fn list_tools(&self) -> Vec<Tool>;
    fn get_tool(&self, request: &ToolRequest) -> Option<Tool> {
        self.list_tools()
            .into_iter()
            .find(|tool| request.matches(tool))
    }

    fn prepare(&self, request: &ToolRequest) -> Result<Duration> {
        self.validate(request)?;
        Ok(self.timeout(request))
    }

    fn validate(&self, request: &ToolRequest) -> Result<()> {
        let tool = self.get_tool(request).ok_or_else(|| request.unknown())?;
        if let Some(input) = &tool.input {
            validate(&compile(input)?, &request.arguments)?;
        }
        Ok(())
    }

    fn timeout(&self, _request: &ToolRequest) -> Duration {
        DEFAULT_TIMEOUT
    }
    fn call(&self, request: ToolRequest, ctx: CallCtx) -> ToolStream<'_>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub source: String,
    pub server_name: String,
    pub tool_name: String,
    pub description: String,
    pub input: Option<Schema>,
    pub capabilities: ToolCapabilities,
}

impl Tool {
    pub fn matches(&self, source: &str, server_name: &str, tool_name: &str) -> bool {
        self.source == source && self.server_name == server_name && self.tool_name == tool_name
    }
}

impl ToolRequest {
    pub fn matches(&self, tool: &Tool) -> bool {
        tool.matches(&self.source, &self.server_name, &self.tool_name)
    }

    pub fn unknown(&self) -> ToolError {
        ToolError::Denied(format!(
            "unknown tool: {}/{}/{}",
            self.source, self.server_name, self.tool_name
        ))
    }
}
