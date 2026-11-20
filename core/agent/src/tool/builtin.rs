use super::{Mode, ToolSchema};
use crate::error::Result;
use async_trait::async_trait;
use serde_json::Value;

/// 进程内工具
#[async_trait]
pub trait Builtin: Send + Sync {
    /// 工具名, 与路由名同一命名空间
    fn name(&self) -> &str;

    fn description(&self) -> Option<&str> {
        None
    }

    /// 参数 schema
    fn parameters(&self) -> Option<ToolSchema> {
        None
    }

    fn mode(&self) -> Mode {
        Mode::Sync
    }

    /// 返回值成为工具结果内容
    async fn call(&self, arguments: Value) -> Result<Value>;
}
