//! 测试程序以子进程模式充当本地 MCP 服务，文件锁用于观测进程退出
use mcp::{CallOutcome, RegistryHandle};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::router::tool::ToolRouter,
    model::{ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde_json::{Value, json};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use topic::Allocator;
use utils::dirs::AppDirs;

const WAIT: Duration = Duration::from_secs(45);

#[derive(Clone)]
struct Service {
    #[expect(dead_code, reason = "accessed by tool_handler")]
    tool_router: ToolRouter<Self>,
    label: String,
}

#[tool_router]
impl Service {
    #[tool(description = "return the service label")]
    async fn echo(&self) -> String {
        record(&self.label, "call");
        self.label.clone()
    }
}

#[tool_handler]
impl ServerHandler for Service {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

fn record(label: &str, event: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(label)
        .expect("record");
    writeln!(file, "{event}").expect("append");
}

async fn serve(label: String) {
    let lock = File::create(format!("{label}.lock")).expect("lock file");
    lock.try_lock().expect("previous instance stopped");
    record(&label, "start");
    if label == "retry" && !Path::new("enabled").exists() {
        return;
    }
    let server = Service {
        tool_router: Service::tool_router(),
        label,
    };
    let _ = server.serve(stdio()).await.expect("serve").waiting().await;
}

fn configure(root: &Path, source: &str, items: &[(&str, &str)], description: &str) {
    fs::create_dir_all(root).expect("package");
    let mut servers = json!({});
    for (name, label) in items {
        let dir = root.join("mcp").join(name);
        fs::create_dir_all(&dir).expect("server directory");
        let file = format!("service{}", env::consts::EXE_SUFFIX);
        let path = dir.join(&file);
        if !path.exists() {
            let exe = env::current_exe().expect("test executable");
            fs::hard_link(&exe, &path)
                .or_else(|_| fs::copy(&exe, &path).map(|_| ()))
                .expect("install service");
        }
        servers[*name] = json!({"command":format!("./{file}"),"args":["--serve",label],"description":description});
    }
    fs::write(
        root.join("mod.json"),
        json!({"name":source,"version":1,"default_enabled":true,"mcp_servers":servers}).to_string(),
    )
    .expect("manifest");
}

async fn until(condition: impl Fn() -> bool) {
    timeout(WAIT, async {
        while !condition() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("service state");
}

fn stopped(dir: &Path, label: &str) -> bool {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(format!("{label}.lock")))
        .is_ok_and(|file| file.try_lock().is_ok())
}

async fn call(registry: &RegistryHandle, source: &str, name: &str) -> CallOutcome {
    registry
        .call(
            source,
            name,
            "echo",
            Value::Object(Default::default()),
            CancellationToken::new(),
            Instant::now() + WAIT,
        )
        .await
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if env::args().nth(1).as_deref() == Some("--serve") {
        return serve(env::args().nth(2).expect("service label")).await;
    }
    let tmp = TempDir::new().expect("temporary root");
    let dirs = AppDirs::under(tmp.path());
    let left = dirs.mod_root("left");
    let right = dirs.mod_root("right");
    configure(&left, "left", &[("a", "old"), ("b", "retained")], "first");
    configure(&right, "right", &[("a", "other")], "first");
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let mut events = app.subscribe();
    let registry = app.registry().clone();
    let a = left.join("mcp").join("a");
    let b = left.join("mcp").join("b");
    let c = left.join("mcp").join("c");
    sleep(Duration::from_millis(200)).await;
    assert!(registry.list_tools().is_empty());
    assert!(!a.join("old").exists());
    let owner = app
        .create_topic("owner", tmp.path())
        .await
        .expect("first owner");
    until(|| registry.list_tools().len() == 3).await;
    assert!(
        matches!(call(&registry,"left","a").await,CallOutcome::Ok(v) if v.to_string().contains("old"))
    );
    let topic = app.create_topic("work", tmp.path()).await.expect("topic");
    topic.open_session("draft").await.expect("agent");
    let mut page = topic.subscribe().await.expect("subscribe");
    let snapshot = serde_json::to_value(page.recv().await.expect("first")).expect("serialize");
    assert_eq!(
        snapshot["event"]["state"]["topics"]["work"]["services"]
            .as_array()
            .expect("services")
            .len(),
        3
    );
    topic.disable_mod("left").await.expect("detach");
    topic.disable_mod("left").await.expect("repeat");
    for kind in ["resources_changed", "mcp", "mcp"] {
        let event = timeout(WAIT, page.recv())
            .await
            .expect("event")
            .expect("live");
        let event = serde_json::to_value(event).expect("wire");
        assert_eq!(event["event"]["event"]["kind"], kind);
        if kind == "mcp" {
            assert_eq!(event["event"]["event"]["change"]["kind"], "unbound");
        }
    }
    assert_eq!(registry.list_tools().len(), 3);
    app.close_topic("work").await.expect("close");
    assert!(
        matches!(call(&registry,"right","a").await,CallOutcome::Ok(v) if v.to_string().contains("other"))
    );

    configure(
        &left,
        "left",
        &[("b", "retained"), ("c", "retry")],
        "changed",
    );
    let mut changes = owner.subscribe().await.expect("owner events");
    app.load(&left).expect("replace");
    assert!(matches!(
        call(&registry, "left", "a").await,
        CallOutcome::Failed(_)
    ));
    until(|| stopped(&a, "old") && stopped(&c, "retry")).await;
    assert_eq!(registry.list_tools().len(), 2);
    timeout(WAIT, async {
        loop {
            let value =
                serde_json::to_value(changes.recv().await.expect("connected")).expect("wire");
            let service = &value["event"]["event"]["change"]["service"];
            if service["server"] == "c" && service["kind"] == "failed" {
                break;
            }
        }
    })
    .await
    .expect("failed service");
    app.create_topic_with_mods("empty", tmp.path(), Default::default())
        .await
        .expect("unrelated topic");
    app.close_topic("empty").await.expect("close empty");
    let mut view = owner.subscribe().await.expect("owner state");
    let snapshot = serde_json::to_value(view.recv().await.expect("snapshot")).expect("wire");
    let service = snapshot["event"]["state"]["topics"]["owner"]["services"]
        .as_array()
        .expect("services")
        .iter()
        .find(|service| service["server"] == "c")
        .expect("failed server");
    assert_eq!(service["state"]["kind"], "failed");
    fs::write(c.join("enabled"), "yes").expect("allow retry");
    app.rescan().expect("retry");
    until(|| registry.list_tools().len() == 3).await;
    assert!(matches!(
        call(&registry, "left", "b").await,
        CallOutcome::Ok(_)
    ));
    assert_eq!(
        fs::read_to_string(b.join("retained")).expect("events"),
        "start\ncall\n"
    );
    assert_eq!(
        fs::read_to_string(c.join("retry")).expect("attempts"),
        "start\nstart\n"
    );
    configure(&left, "left", &[("b", "new")], "changed");
    app.rescan().expect("replace target");
    assert!(matches!(
        call(&registry, "left", "b").await,
        CallOutcome::Failed(_)
    ));
    until(|| stopped(&b, "retained") && stopped(&c, "retry") && registry.list_tools().len() == 2)
        .await;
    assert!(
        matches!(call(&registry,"left","b").await,CallOutcome::Ok(v) if v.to_string().contains("new"))
    );
    let replacement = timeout(WAIT, async {
        let mut states = Vec::new();
        loop {
            let value =
                serde_json::to_value(changes.recv().await.expect("connected")).expect("wire");
            let change = &value["event"]["event"]["change"];
            let service = &change["service"];
            if change["kind"] == "state_changed"
                && service["source"] == "left"
                && service["server"] == "b"
            {
                states.push(service["kind"].clone());
                if service["kind"] == "ready" {
                    return states;
                }
            }
        }
    })
    .await
    .expect("replacement events");
    assert_eq!(replacement, ["stopping", "stopped", "starting", "ready"]);
    owner.disable_mod("left").await.expect("last owner");
    assert!(matches!(
        call(&registry, "left", "b").await,
        CallOutcome::Failed(_)
    ));
    owner.enable_mod("left").await.expect("immediate reattach");
    until(|| registry.list_tools().len() == 2).await;
    let mut page = owner.subscribe().await.expect("rebound topic");
    let snapshot = serde_json::to_value(page.recv().await.expect("snapshot")).expect("wire");
    let rebound = snapshot["event"]["state"]["topics"]["owner"]["services"]
        .as_array()
        .expect("services")
        .iter()
        .find(|s| s["source"] == "left")
        .expect("rebound");
    assert_eq!(rebound["state"]["kind"], "ready");
    owner.disable_mod("left").await.expect("final release");
    until(|| stopped(&b, "new")).await;
    app.unload("left").expect("unload");
    assert_eq!(registry.list_tools().len(), 1);
    let lifecycle = timeout(WAIT, async {
        let mut seen = Vec::new();
        loop {
            let entry =
                serde_json::to_value(events.recv().await.expect("app events")).expect("wire");
            let evt = &entry["event"];
            if evt["kind"] == "mcp"
                && evt["change"]["source"] == "left"
                && evt["change"]["server"] == "b"
            {
                let state = evt["change"]["kind"].as_str().expect("kind");
                seen.push(state.to_string());
                if state == "removed" {
                    return seen;
                }
            }
        }
    })
    .await
    .expect("lifecycle");
    assert_eq!(
        lifecycle,
        [
            "starting", "ready", "stopping", "stopped", "starting", "ready", "stopping", "stopped",
            "removed"
        ]
    );
    app.shutdown().await;
    assert!(registry.list_tools().is_empty());
    until(|| stopped(&b, "new") && stopped(&right.join("mcp").join("a"), "other")).await;
}
