use futures::StreamExt;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tools::{
    CallCtx, Capability, Result, ToolCapabilities, ToolChunk, ToolHost, ToolRequest, ToolStream,
    once, tool, tool_router,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// Input text
    text: String,
}

struct Demo;

#[tool_router(host, source = "demo", server = "echo", capabilities = ToolCapabilities::NONE)]
impl Demo {
    /// Echo the input
    #[tool(name = "repeat")]
    async fn echo(&self, args: Args, #[context] ctx: CallCtx) -> Result<Value> {
        Ok(json!([args.text, ctx.call_id]))
    }

    #[tool(stream, description = "A stream", capabilities = ToolCapabilities::STANDARD.with(Capability::Fork))]
    fn ping(&self) -> ToolStream<'_> {
        once(async { Ok(json!(true)) })
    }
}

async fn call(name: &str, args: Value) -> Result<ToolChunk> {
    let ctx = CallCtx {
        extensions: Default::default(),
        node: 1,
        call_id: "id".into(),
        deadline: Instant::now() + Duration::from_secs(1),
        cancel: CancellationToken::new(),
    };
    let request = ToolRequest {
        source: "_builtin".into(),
        server_name: "echo".into(),
        tool_name: name.into(),
        arguments: args,
    };
    Demo.call(request, ctx).next().await.expect("one response")
}

#[tokio::test]
async fn methods_describe_and_dispatch_the_same_tools() {
    assert_eq!(Demo.source(), "demo");
    let tools = Demo.list_tools();
    assert_eq!(tools.len(), 2);
    let echo = &tools[1];
    assert!(echo.matches("_builtin", "echo", "repeat"));
    assert_eq!(echo.capabilities, ToolCapabilities::NONE);
    assert_eq!(echo.description, "Echo the input");
    let schema = echo.input.as_ref().expect("schema").as_value();
    assert_eq!(schema["required"], json!(["text"]));
    assert!(schema["properties"].get("ctx").is_none());
    assert_eq!(schema["properties"]["text"]["description"], "Input text");
    assert!(tools[0].capabilities.contains(Capability::Approval));
    assert!(tools[0].capabilities.contains(Capability::Fork));
    assert_eq!(tools[0].description, "A stream");
    assert_eq!(
        call("repeat", json!({"text":"hi"})).await.expect("echo"),
        ToolChunk::Finish(json!(["hi", "id"]))
    );
    assert_eq!(
        call("ping", json!({})).await.expect("ping"),
        ToolChunk::Finish(json!(true))
    );
    assert!(call("ping", json!({"extra":1})).await.is_err());
    assert!(call("repeat", json!({})).await.is_err());
    assert!(call("echo", json!({})).await.is_err());
}
