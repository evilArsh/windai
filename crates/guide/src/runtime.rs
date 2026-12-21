use mcp::McpEvent;
use tools::{tool, tool_router};
use topic::{Runtime, RuntimeInfo};

pub struct RuntimeTools(pub Runtime);

#[tool_router(host, source = "runtime")]
impl RuntimeTools {
    #[tool(description = "Show the Windai version, system details and data paths.")]
    pub fn environment(&self) -> &RuntimeInfo {
        self.0.environment()
    }

    #[tool(description = "List this topic's MCP services, connection status and tools.")]
    pub fn services(&self) -> Vec<McpEvent> {
        self.0.services()
    }
}
