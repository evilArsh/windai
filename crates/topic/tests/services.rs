use rmcp::{
    ServerHandler, ServiceExt,
    model::{ServerCapabilities, ServerConfig},
    transport::stdio,
};
use serde_json::json;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast::{Receiver, error::TryRecvError};
use tokio::time::{sleep, timeout};
use topic::{Allocator, TopicEvent};
use utils::dirs::AppDirs;

const WAIT: Duration = Duration::from_secs(45);

struct Service;

impl ServerHandler for Service {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

async fn serve(label: String) {
    let lock = File::create(format!("{label}.lock")).expect("lock file");
    lock.try_lock().expect("previous instance stopped");
    let server = Service.serve(stdio()).await.expect("serve");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(label)
        .expect("record");
    writeln!(file, "start").expect("append");
    let _ = server.waiting().await;
}

fn configure(root: &Path, label: &str) {
    let dir = root.join("mcp").join("test");
    fs::create_dir_all(&dir).expect("server directory");
    let file = format!("service{}", env::consts::EXE_SUFFIX);
    let path = dir.join(&file);
    if !path.exists() {
        let exe = env::current_exe().expect("test executable");
        fs::hard_link(&exe, &path)
            .or_else(|_| fs::copy(&exe, &path).map(|_| ()))
            .expect("install service");
    }
    let manifest = json!({
        "name":"demo", "version":"1", "default_enabled":true
    });
    fs::write(root.join("mod.json"), manifest.to_string()).expect("manifest");
    fs::create_dir_all(root.join("mcp")).expect("mcp directory");
    let servers = json!({
        "test":{"command":format!("./{file}"),"args":["--serve",label]}
    });
    fs::write(root.join("mcp/servers.json"), servers.to_string()).expect("servers");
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

async fn wait_ready(events: &mut Receiver<TopicEvent>) {
    timeout(WAIT, async {
        loop {
            if let TopicEvent::Mcp { event } = events.recv().await.unwrap() {
                assert_eq!(
                    (event.source.as_str(), event.server.as_str()),
                    ("demo", "test")
                );
                if matches!(event.state, mcp::ServiceState::Ready { .. }) {
                    break;
                }
            }
        }
    })
    .await
    .expect("ready service");
}

fn stopped(dir: &Path, label: &str) -> bool {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(format!("{label}.lock")))
        .is_ok_and(|file| file.try_lock().is_ok())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if env::args().nth(1).as_deref() == Some("--serve") {
        return serve(env::args().nth(2).expect("service label")).await;
    }
    let tmp = TempDir::new().expect("temporary root");
    let dirs = AppDirs::under(tmp.path());
    let root = dirs.mod_root("demo");
    let server = root.join("mcp").join("test");
    configure(&root, "old");
    let mut app = Allocator::open(dirs, Default::default()).expect("allocator");
    let owner = app.create_topic("owner", tmp.path()).await.expect("owner");
    until(|| server.join("old").exists()).await;
    let other = app.create_topic("other", tmp.path()).await.expect("other");
    owner.set_mod_enabled("demo", false).await.expect("disable");
    let mut disabled = owner.subscribe().await.expect("disabled topic");
    let mut enabled = other.subscribe().await.expect("enabled topic");
    app.rescan().await.expect("unchanged");
    assert!(!stopped(&server, "old"));
    configure(&root, "new");
    app.load(&root).await.expect("replace");
    until(|| stopped(&server, "old") && server.join("new").exists()).await;
    assert_eq!(
        fs::read_to_string(server.join("old")).expect("starts"),
        "start\n"
    );
    wait_ready(&mut enabled).await;
    let runtime = other.runtime().await.expect("enabled runtime");
    let ready = runtime.services();
    assert!(
        ready
            .iter()
            .any(|event| matches!(event.state, mcp::ServiceState::Ready { .. }))
    );
    app.rescan().await.expect("rescan ready service");
    assert_eq!(runtime.services(), ready);
    assert!(matches!(disabled.try_recv(), Err(TryRecvError::Empty)));
    other
        .set_mod_enabled("demo", false)
        .await
        .expect("last owner");
    until(|| stopped(&server, "new")).await;
    owner.set_mod_enabled("demo", true).await.expect("enable");
    until(|| fs::read_to_string(server.join("new")).is_ok_and(|s| s == "start\nstart\n")).await;
    wait_ready(&mut disabled).await;
    app.shutdown().await;
    until(|| stopped(&server, "new")).await;
}
