use super::{Result, ToolError};
use serde::Serialize;
use serde_json::Value;
use std::error::Error;

pub trait IntoToolResult {
    fn into_tool_result(self) -> Result<Value>;
}

impl<T: Serialize> IntoToolResult for T {
    fn into_tool_result(self) -> Result<Value> {
        serde_json::to_value(self)
            .map_err(|error| ToolError::Internal(format!("cannot serialize tool result: {error}")))
    }
}

impl ToolError {
    pub fn from_service(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        match error.into().downcast::<Self>() {
            Ok(error) => *error,
            Err(error) => Self::Denied(error.to_string()),
        }
    }
}
