use super::ToolSchema;

/// 外部 MCP 服务暴露的一个工具
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub description: Option<String>,
    pub parameters: Option<ToolSchema>,
}

impl McpTool {
    /// 发送给模型的工具名
    pub fn exposed_name(&self) -> String {
        format!("{}__{}", self.server, self.name)
    }
}
