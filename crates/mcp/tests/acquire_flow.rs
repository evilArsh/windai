//! acquire 一个 stdio 服务, 列出工具, 完成一次调用
//!
//! ```bash
//! cargo test -p mcp --test acquire_flow -- --include-ignored --nocapture
//! ```
//!
//! 需要 `uvx` 与网络, 首次运行要解析并安装 `mcp-server-fetch`

use mcp::{
    CallOutcome, McpConfig, McpDefinition, McpOptions, RegistryHandle, ToolDescriptor, init,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

const SOURCE: &str = "demo";
const SERVER: &str = "fetch";
const TOOL: &str = "fetch";

/// 固定页面, 断言读它返回的标题
const URL: &str = "https://example.com";
const TITLE: &str = "Example Domain";

/// 首次启动包含解析与安装包的耗时
const STARTUP_TIMEOUT: Duration = Duration::from_secs(240);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// 轮询快照的间隔
const POLL: Duration = Duration::from_millis(20);

fn definition(source: &str) -> McpDefinition {
    McpDefinition {
        source: source.to_owned(),
        name: SERVER.to_owned(),
        description: None,
        config: McpConfig::Stdio {
            command: "uvx".to_owned(),
            args: vec!["mcp-server-fetch".to_owned()],
            env: BTreeMap::new(),
            cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        },
    }
}

/// 快照里属于该服务的工具
fn tools(registry: &RegistryHandle, source: &str) -> Vec<ToolDescriptor> {
    registry
        .list_tools()
        .into_iter()
        .filter(|bound| bound.source == source && bound.server == SERVER)
        .map(|bound| bound.tool)
        .collect()
}

async fn wait_for_tools(registry: &RegistryHandle, source: &str) -> Vec<ToolDescriptor> {
    timeout(STARTUP_TIMEOUT, async {
        loop {
            let listed = tools(registry, source);
            if !listed.is_empty() {
                return listed;
            }
            sleep(POLL).await;
        }
    })
    .await
    .expect("the server publishes its tools before the timeout")
}

async fn wait_for_no_tools(registry: &RegistryHandle) {
    timeout(CALL_TIMEOUT, async {
        while !tools(registry, SOURCE).is_empty() {
            sleep(POLL).await;
        }
    })
    .await
    .expect("the released server leaves the snapshot before the timeout");
}

async fn call(registry: &RegistryHandle, source: &str) -> CallOutcome {
    let arguments = serde_json::json!({ "url": URL });
    let deadline = Instant::now() + CALL_TIMEOUT;
    registry
        .call(
            source,
            SERVER,
            TOOL,
            arguments,
            CancellationToken::new(),
            deadline,
        )
        .await
}

#[ignore = "need network and uvx"]
#[tokio::test]
async fn an_acquired_server_lists_and_calls_its_tools() {
    let _ = env_logger::builder()
        .parse_env(env_logger::Env::default().default_filter_or("info"))
        .filter_module("acquire_flow", log::LevelFilter::Debug)
        .try_init();

    let registry = init(McpOptions {
        connect_timeout: STARTUP_TIMEOUT,
    });

    // acquire 只把命令入队, 工具清单要等 serve 建连并读完清单后才出现
    registry.acquire(definition(SOURCE));
    let listed = wait_for_tools(&registry, SOURCE).await;
    log::info!("tools: {listed:?}");

    let tool = listed
        .iter()
        .find(|tool| tool.name == TOOL)
        .expect("the server exposes the fetch tool");
    assert!(
        tool.input_schema["properties"]["url"].is_object(),
        "the fetch tool takes a url: {:?}",
        tool.input_schema
    );

    let outcome = call(&registry, SOURCE).await;
    let CallOutcome::Ok(payload) = outcome else {
        panic!("the fetch call must succeed, got {outcome:?}")
    };
    log::info!("payload: {payload}");
    let text = payload.to_string();
    assert!(
        text.contains(TITLE),
        "the page title must appear in the payload: {text}"
    );

    assert!(!registry.acquire(definition(SOURCE)));
    for _ in 0..100 {
        assert!(
            !tools(&registry, SOURCE).is_empty(),
            "re-acquire must keep the running server"
        );
        sleep(Duration::from_millis(5)).await;
    }
    let reused = call(&registry, SOURCE).await;
    assert!(
        matches!(reused, CallOutcome::Ok(_)),
        "the reused server still answers: {reused:?}"
    );

    let other = "other_mod";
    registry.acquire(definition(other));
    wait_for_tools(&registry, other).await;
    registry.release(SOURCE, SERVER);
    wait_for_no_tools(&registry).await;
    let gone = call(&registry, SOURCE).await;
    assert!(
        matches!(gone, CallOutcome::Failed(_)),
        "a released server cannot be called: {gone:?}"
    );

    assert!(matches!(call(&registry, other).await, CallOutcome::Ok(_)));
    registry.shutdown().await;
}

#[tokio::test]
async fn a_released_service_can_start_again_without_residual_tools() {
    let registry = mcp::init(McpOptions::default());
    let mut rx = registry.subscribe();
    let mut spec = definition(SOURCE);
    spec.config = McpConfig::Stdio {
        command: "/no-such-windai-test-program".into(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: std::env::temp_dir(),
    };
    assert!(registry.acquire(spec.clone()));
    assert!(!registry.acquire(spec.clone()));
    for kind in ["starting", "failed"] {
        let event = timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("event")
            .expect("connected");
        let public = serde_json::to_value(event).expect("serialize");
        assert_eq!(public["kind"], kind);
        assert!(!public.to_string().contains("no-such"));
    }
    registry.release(SOURCE, SERVER);
    assert_eq!(
        timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("removed")
            .expect("event")
            .state,
        mcp::ServiceState::Removed
    );
    registry.acquire(spec);
    let started = timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("start")
        .expect("event");
    assert_eq!(started.state, mcp::ServiceState::Starting);
    registry.release(SOURCE, SERVER);
    assert!(registry.list_tools().is_empty());
    registry.shutdown().await;
}

#[tokio::test]
async fn services_report_the_failure_stage_only_for_visible_servers() {
    let registry = init(McpOptions::default());
    let visible = registry.filtered(|id, _| id.source == SOURCE);
    let hidden = registry.filtered(|_, _| false);
    let mut events = registry.subscribe();
    let mut missing = definition(SOURCE);
    if let McpConfig::Stdio { command, .. } = &mut missing.config {
        *command = "/this-command-does-not-exist/windai-test".to_owned();
    }
    assert!(registry.acquire(missing));
    assert!(hidden.services().is_empty());
    let event = timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if matches!(event.state, mcp::ServiceState::Failed { .. }) {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(event.state, mcp::ServiceState::Failed { stage: "start" });
    assert_eq!(visible.services(), [event]);
    assert!(hidden.services().is_empty());
    registry.release(SOURCE, SERVER);
    assert!(visible.services().is_empty());
    registry.shutdown().await;
}
