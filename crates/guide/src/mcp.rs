use async_stream::try_stream;
use futures::StreamExt;
use mcp::{CallEvent, CallOutcome, RegistryHandle};
use schemars::Schema;
use std::time::Duration;
use tools::{
    CallCtx, Tool, ToolCapabilities, ToolChunk, ToolDelta, ToolError, ToolHost, ToolProgress,
    ToolRequest, ToolStream,
};

pub struct Mcp(pub RegistryHandle);

impl Mcp {
    pub const SOURCE: &str = "mcp";
}

impl ToolHost for Mcp {
    fn source(&self) -> &str {
        Self::SOURCE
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
                    capabilities: ToolCapabilities::STANDARD,
                })
            })
            .collect()
    }

    fn timeout(&self, _: &ToolRequest) -> Duration {
        Duration::from_secs(120)
    }

    fn call(&self, request: ToolRequest, ctx: CallCtx) -> ToolStream<'_> {
        Box::pin(try_stream! {
            let ToolRequest { source, server_name, tool_name, arguments } = request;
            let mut stream = self.0.call_stream(&source, &server_name, &tool_name, arguments, ctx.cancel, ctx.deadline);
            while let Some(event) = stream.next().await {
                match event {
                    CallEvent::Progress {progress, total, message} => {
                        yield ToolChunk::Delta(ToolDelta::Progress(ToolProgress {progress,total,message}));
                    }
                    CallEvent::Finish(CallOutcome::Ok(value)) => {
                        yield ToolChunk::Finish(value);
                        return;
                    }
                    CallEvent::Finish(CallOutcome::Failed(_)) => {
                        Err(ToolError::Denied(format!("MCP call failed: {source}/{server_name}/{tool_name}")))?;
                    }
                }
            }
        })
    }
}
