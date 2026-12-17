use futures::{FutureExt, StreamExt, stream};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;
use tools::{
    BUILTIN_SOURCE, CallCtx, DEFAULT_TIMEOUT, ToolChunk, ToolDelta, ToolError, ToolHost,
    ToolRequest, ToolRouter, ToolStream, tool, tool_handler, tool_router,
};

/// A new Mod to install
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InstallArgs {
    /// Mod name. The name builtin is reserved
    #[schemars(length(min = 1))]
    name: String,
}

#[derive(Serialize)]
struct ModInfo {
    name: String,
}

#[derive(Debug, thiserror::Error)]
#[error("reserved name")]
struct ReservedName;

type Result<T> = std::result::Result<T, ReservedName>;

struct State {
    owner: String,
}

struct Service {
    routes: ToolRouter<Self>,
    ready: Notify,
}

#[tool_router(router = modules, server = "mods")]
impl Service {
    #[tool(description = "Install a Mod.")]
    async fn install(&self, args: InstallArgs) -> Result<ModInfo> {
        if args.name == "builtin" {
            return Err(ReservedName);
        }
        Ok(ModInfo { name: args.name })
    }

    #[tool(description = "Identify the service owner.")]
    fn owner(&self, #[context] state: Arc<State>) -> String {
        state.owner.clone()
    }
}

#[tool_router(router = events, server = "jobs")]
impl Service {
    #[tool(stream, description = "Stream job progress until completion.")]
    fn watch(&self) -> ToolStream<'_> {
        stream::iter(["starting", "running"])
            .map(|text| Ok(ToolChunk::Delta(ToolDelta::Text { text: text.into() })))
            .chain(stream::once(async {
                self.ready.notified().await;
                Ok(ToolChunk::Finish(json!("done")))
            }))
            .boxed()
    }
}

#[tool_handler(source = "service", router = self.routes)]
impl ToolHost for Service {
    fn timeout(&self, _: &ToolRequest) -> Duration {
        Duration::from_secs(42)
    }
}

impl Service {
    fn new() -> Self {
        let mut routes = Self::modules();
        routes.merge(Self::events()).unwrap();
        Self {
            routes,
            ready: Notify::new(),
        }
    }

    async fn reply(&self, request: ToolRequest, ctx: CallCtx) -> tools::Result<ToolChunk> {
        let mut stream = self.call(request, ctx);
        let result = stream.next().await.expect("one response");
        assert!(stream.next().await.is_none());
        result
    }

    async fn assert_unknown(&self, request: ToolRequest) {
        assert!(self.get_tool(&request).is_none());
        assert!(matches!(self.prepare(&request), Err(ToolError::Denied(_))));
        assert!(matches!(
            self.reply(request, context()).await,
            Err(ToolError::Denied(_))
        ));
    }
}

fn context() -> CallCtx {
    CallCtx {
        extensions: Default::default(),
        node: 1,
        call_id: "install-1".into(),
        deadline: Instant::now() + DEFAULT_TIMEOUT,
        cancel: Default::default(),
    }
}

fn request(server: &str, tool: &str, arguments: Value) -> ToolRequest {
    ToolRequest {
        source: BUILTIN_SOURCE.into(),
        server_name: server.into(),
        tool_name: tool.into(),
        arguments,
    }
}

#[tokio::test]
async fn install_preserves_the_typed_method_and_serializes_only_at_dispatch() {
    let host = Service::new();
    let direct = host
        .install(InstallArgs {
            name: "demo".into(),
        })
        .await
        .unwrap();
    assert_eq!(direct.name, "demo");
    let install = |name| request("mods", "install", json!({"name": name}));
    assert_eq!(
        host.prepare(&install("demo")).unwrap(),
        Duration::from_secs(42)
    );
    assert!(matches!(
        host.prepare(&install("")),
        Err(ToolError::Denied(_))
    ));
    assert_eq!(
        host.reply(install("demo"), context()).await.unwrap(),
        ToolChunk::Finish(serde_json::to_value(direct).unwrap())
    );
    assert!(matches!(
        host.reply(install("builtin"), context()).await,
        Err(ToolError::Denied(message)) if message == "reserved name"
    ));
    assert!(matches!(
        host.reply(install(""), context()).await,
        Err(ToolError::Denied(_))
    ));
}

#[tokio::test]
async fn extensions_cannot_be_supplied_as_tool_arguments() {
    let host = Service::new();
    let owner = || request("mods", "owner", json!({}));
    let mut ctx = context();
    ctx.extensions.insert(Arc::new(State {
        owner: "alice".into(),
    }));
    assert_eq!(
        host.reply(owner(), ctx.clone()).await.unwrap(),
        ToolChunk::Finish(json!("alice"))
    );
    assert!(matches!(
        host.reply(owner(), context()).await,
        Err(ToolError::Internal(_))
    ));
    let forged = request("mods", "owner", json!({"state": {"owner": "bob"}}));
    assert!(matches!(
        host.reply(forged, ctx).await,
        Err(ToolError::Denied(_))
    ));
}

#[tokio::test]
async fn stream_delivers_each_delta_before_the_host_can_finish() {
    let host = Service::new();
    let mut output = host.call(request("jobs", "watch", json!({})), context());
    for text in ["starting", "running"] {
        assert_eq!(
            output
                .next()
                .now_or_never()
                .expect("live output")
                .unwrap()
                .unwrap(),
            ToolChunk::Delta(ToolDelta::Text { text: text.into() })
        );
    }
    assert!(output.next().now_or_never().is_none());
    host.ready.notify_one();
    assert_eq!(
        output.next().await.unwrap().unwrap(),
        ToolChunk::Finish(json!("done"))
    );
    assert!(output.next().await.is_none());
}

#[tokio::test]
async fn lookup_and_dispatch_enforce_the_full_route_and_enabled_state() {
    let mut host = Service::new();
    assert_eq!(host.source(), "service");
    assert_eq!(host.list_tools().len(), 3);
    let install = || request("mods", "install", json!({"name":"demo"}));
    host.assert_unknown(ToolRequest {
        source: "other".into(),
        ..install()
    })
    .await;
    host.assert_unknown(request("jobs", "install", json!({"name":"demo"})))
        .await;
    host.assert_unknown(request("mods", "missing", json!({})))
        .await;
    assert!(host.routes.set_enabled("install", false));
    assert_eq!(host.list_tools().len(), 2);
    host.assert_unknown(install()).await;
    assert!(host.routes.set_enabled("install", true));
    assert!(host.get_tool(&install()).is_some());
    assert!(host.reply(install(), context()).await.is_ok());
}

#[test]
fn a_merge_conflict_does_not_partially_register_new_routes() {
    let mut routes = Service::events();
    let original = routes.list_all();
    let conflict = routes.merge(Service::new().routes);
    assert!(matches!(conflict, Err(ToolError::Internal(message)) if message.contains("watch")));
    assert_eq!(routes.list_all(), original);
    let duplicate = ToolRouter::try_from_routes([
        Service::events().remove_route("watch").unwrap(),
        Service::events().remove_route("watch").unwrap(),
    ]);
    assert!(matches!(duplicate, Err(ToolError::Internal(message)) if message.contains("watch")));
}
