//! acquire 一个 stdio 服务, 列出工具, 完成一次调用
//!
//! ```bash
//! cargo test -p wind-mcp --test acquire_flow -- --include-ignored --nocapture
//! ```
//!
//! 需要 `uvx` 与网络, 首次运行要解析并安装 `mcp-server-fetch`

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use wind_mcp::{
    CallOutcome, McpConfig, McpDefinition, McpOptions, RegistryHandle, ToolDescriptor, init,
};

/// 服务名, 同时是注册表里的槽位名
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

fn definition() -> McpDefinition {
    McpDefinition {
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
fn tools(registry: &RegistryHandle) -> Vec<ToolDescriptor> {
    registry
        .list_tools()
        .into_iter()
        .filter(|bound| bound.server == SERVER)
        .map(|bound| bound.tool)
        .collect()
}

async fn wait_for_tools(registry: &RegistryHandle) -> Vec<ToolDescriptor> {
    timeout(STARTUP_TIMEOUT, async {
        loop {
            let listed = tools(registry);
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
        while !tools(registry).is_empty() {
            sleep(POLL).await;
        }
    })
    .await
    .expect("the released server leaves the snapshot before the timeout");
}

async fn call(registry: &RegistryHandle) -> CallOutcome {
    let arguments = serde_json::json!({ "url": URL });
    let deadline = Instant::now() + CALL_TIMEOUT;
    registry
        .call(SERVER, TOOL, arguments, CancellationToken::new(), deadline)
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
    registry.acquire(definition());
    let listed = wait_for_tools(&registry).await;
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

    let outcome = call(&registry).await;
    let CallOutcome::Ok(payload) = outcome else {
        panic!("the fetch call must succeed, got {outcome:?}")
    };
    log::info!("payload: {payload}");
    let text = payload.to_string();
    assert!(
        text.contains(TITLE),
        "the page title must appear in the payload: {text}"
    );

    // 同定义再次 acquire 命中 matches 分支, 在位连接不被拆除
    registry.acquire(definition());
    for _ in 0..100 {
        assert!(
            !tools(&registry).is_empty(),
            "re-acquire must keep the running server"
        );
        sleep(Duration::from_millis(5)).await;
    }
    let reused = call(&registry).await;
    assert!(
        matches!(reused, CallOutcome::Ok(_)),
        "the reused server still answers: {reused:?}"
    );

    registry.release(SERVER);
    wait_for_no_tools(&registry).await;
    let gone = call(&registry).await;
    assert!(
        matches!(gone, CallOutcome::Failed(_)),
        "a released server cannot be called: {gone:?}"
    );

    registry.shutdown().await;
}
