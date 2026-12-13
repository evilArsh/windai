use ::mcp::BUILTIN_SOURCE;
use agent::tools::Tool;
use schemars::Schema;

pub mod fs;
pub mod mcp;
pub mod skills;

fn descriptor(server_name: &str, tool_name: &str, description: &str, input: Schema) -> Tool {
    Tool {
        source: BUILTIN_SOURCE.into(),
        server_name: server_name.into(),
        tool_name: tool_name.into(),
        description: description.into(),
        input: Some(input),
        mode: true,
        fork: false,
        approval: true,
    }
}
