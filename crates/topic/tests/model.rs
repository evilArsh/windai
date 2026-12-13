use agent::context::{Context, Kind};
use agent::tree::Phase;
use ai::{Content, Message, Role};
use serde_json::{Value, json};
use std::fs;
use std::net::Ipv4Addr;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::time::timeout;
use topic::Allocator;
use utils::{client, dirs::AppDirs};

const WAIT: Duration = Duration::from_secs(20);

fn model(dirs: &AppDirs, listener: &TcpListener, source: &str, key: &str, temperature: f64) {
    let dir = dirs.mod_root(source);
    fs::create_dir_all(dir.join("models")).expect("models");
    fs::write(
        dir.join("mod.json"),
        json!({"name":source,"version":1,"default_enabled":true}).to_string(),
    )
    .expect("manifest");
    let file = json!({
        "adapter":"openai_completion","api_key":key,"base_url":format!("http://{}",listener.local_addr().expect("address")),
        "models":[{"name":"chat","rule":[{"kind":"set","path":"temperature","value":temperature}]}]
    });
    fs::write(dir.join("models").join("local.json"), file.to_string()).expect("provider");
}

async fn request(listener: &TcpListener, key: &str) -> (TcpStream, Value) {
    timeout(WAIT, async {
        let (socket, _) = listener.accept().await.expect("connection");
        let mut reader = BufReader::new(socket);
        let mut length = None;
        let mut auth = None;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).await.expect("header"), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => {
                        length = Some(value.trim().parse::<usize>().expect("length"))
                    }
                    "authorization" => auth = Some(value.trim().to_owned()),
                    _ => (),
                }
            }
        }
        assert_eq!(auth, Some(format!("Bearer {key}")));
        let mut bytes = vec![0; length.expect("body length")];
        reader.read_exact(&mut bytes).await.expect("read body");
        (
            reader.into_inner(),
            serde_json::from_slice(&bytes).expect("json body"),
        )
    })
    .await
    .expect("request before timeout")
}

async fn reply(mut socket: TcpStream, calls: Vec<Value>) {
    let (message, reason) = if calls.is_empty() {
        (json!({"role":"assistant","content":"finished"}), "stop")
    } else {
        (json!({"role":"assistant","tool_calls":calls}), "tool_calls")
    };
    let body = json!({"id":"test","created":1,"object":"chat.completion","model":"chat","choices":[{"index":0,"finish_reason":reason,"message":message}]}).to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket
        .write_all(response.as_bytes())
        .await
        .expect("response");
}

async fn event(
    rx: &mut broadcast::Receiver<Context>,
    matches: impl Fn(&Context) -> bool,
) -> Context {
    timeout(WAIT, async {
        loop {
            let entry = rx.recv().await.expect("agent event");
            if let Kind::Fault { error, .. } = &entry.data {
                panic!("unexpected fault {error}");
            }
            if matches(&entry) {
                return entry;
            }
        }
    })
    .await
    .expect("event before timeout")
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"type":"function","id":id,"function":{"name":name,"arguments":arguments.to_string()}})
}

fn task(text: &str) -> Message {
    Message::new(Role::User, vec![Content::new_text(text)])
}

#[tokio::test]
async fn requests_recheck_configuration_on_continuation_but_sync_resources_only_on_new_tasks() {
    client::get().expect("initialize HTTP client");
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listen");
    model(&dirs, &listener, "one", "original-key", 0.1);
    model(&dirs, &listener, "two", "", 0.9);
    let prompts = dirs.mod_root("one").join("prompts");
    fs::create_dir(&prompts).expect("prompts");
    fs::write(prompts.join("style.md"), "A1").expect("first");
    fs::write(tmp.path().join("example.txt"), "workspace-text").expect("workspace");
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    assert_eq!(app.snapshot().models().count(), 2);
    let topic = app.create_topic("work", tmp.path()).await.expect("topic");
    let agent = topic.open_session("draft").await.expect("agent");
    let mut events = agent.subscribe();
    agent.enqueue(None, task("first")).await.expect("task");
    let (socket, initial) = request(&listener, "original-key").await;
    assert_eq!(initial["temperature"], 0.1);
    assert_eq!(initial["messages"][0]["role"], "system");
    assert!(
        initial["messages"][0]["content"]
            .as_str()
            .expect("prompt")
            .contains("A1")
    );
    assert_eq!(initial["messages"][1]["content"], "first");
    assert!(!initial.to_string().contains("prompt_meta"));
    reply(
        socket,
        vec![call(
            "read",
            "fs_m__builtin_m_fs_m_read",
            json!({"params":{"path":"example.txt"},"approval":true}),
        )],
    )
    .await;
    let approval = event(&mut events, |e| matches!(e.data, Kind::Approve { .. })).await;
    let mut pending = topic
        .subscribe_session("draft")
        .await
        .expect("live session");
    let state = serde_json::to_value(pending.recv().await.expect("first frame")).expect("wire");
    let node = &state["event"]["state"]["topics"]["work"]["sessions"]["draft"]["nodes"]
        [approval.node.to_string()];
    assert_eq!(node["phase"], "suspended");
    assert_eq!(node["approval"]["call_id"], "read");
    assert_eq!(node["parent"], 1);
    drop(pending);
    agent.enqueue(None, task("queued")).await.expect("queue");
    model(&dirs, &listener, "one", "rotated-key", 0.3);
    app.rescan().expect("rotate");
    assert!(
        topic
            .session_snapshot("draft")
            .await
            .expect("preview")
            .nodes[&1]
            .preview
            .is_none()
    );
    fs::write(prompts.join("style.md"), "A2").expect("second");
    app.rescan().expect("change");
    agent.approve(approval.node, "read").await.expect("approve");
    let (socket, continued) = request(&listener, "rotated-key").await;
    assert_eq!(continued["temperature"], 0.3);
    let messages = &continued["messages"];
    assert_eq!(messages.as_array().expect("messages").len(), 4);
    assert!(
        messages[3]["content"]
            .as_str()
            .expect("result")
            .contains("workspace-text")
    );
    assert!(!messages.to_string().contains("A2"));
    reply(
        socket,
        vec![call(
            "skills",
            "skills_m__builtin_m_skills_m_list",
            json!({"params":{},"approval":true}),
        )],
    )
    .await;
    let approval = event(&mut events, |e| matches!(e.data, Kind::Approve { .. })).await;
    model(&dirs, &listener, "one", "", 0.1);
    model(&dirs, &listener, "two", "replacement-key", 0.9);
    app.rescan().expect("disable");
    agent
        .approve(approval.node, "skills")
        .await
        .expect("approve");
    let (socket, fallback) = request(&listener, "replacement-key").await;
    assert_eq!(fallback["temperature"], 0.9);
    assert!(!fallback["messages"].to_string().contains("A2"));
    model(&dirs, &listener, "one", "restored-key", 0.5);
    app.rescan().expect("restore original");
    reply(socket, vec![]).await;

    event(&mut events, |e| {
        e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done })
    })
    .await;
    let (socket, next) = request(&listener, "replacement-key").await;
    let content = &next["messages"][7]["content"];
    assert!(
        content[0]["text"]
            .as_str()
            .expect("reminder")
            .contains("A2")
    );
    assert_eq!(content[1]["text"], "queued");
    let child = |id: &str, fork: bool| {
        call(
            id,
            "agent_m_two_m_model_m_chat",
            json!({"fork":fork,"params":[Content::new_text(id)]}),
        )
    };
    reply(socket, vec![child("fork", true), child("fresh", false)]).await;
    let mut sizes = Vec::new();
    for _ in 0..2 {
        let (socket, body) = request(&listener, "replacement-key").await;
        let messages = body["messages"].as_array().expect("history");
        sizes.push(messages.len());
        assert!(!body["messages"].to_string().contains("queued"));
        if messages.len() == 2 {
            assert!(
                messages[0]["content"]
                    .as_str()
                    .expect("full")
                    .contains("A2")
            );
            assert_eq!(messages[1]["content"], "fresh");
        } else {
            assert!(
                messages[0]["content"]
                    .as_str()
                    .expect("inherited")
                    .contains("A1")
            );
            assert!(
                messages[7]["content"][0]["text"]
                    .as_str()
                    .expect("delta")
                    .contains("A2")
            );
            assert_eq!(messages[7]["content"][1]["text"], "fork");
        }
        reply(socket, vec![]).await;
    }
    sizes.sort();
    assert_eq!(sizes, [2, 8]);
    let (socket, _) = request(&listener, "replacement-key").await;
    reply(socket, vec![]).await;
    event(&mut events, |e| {
        e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done })
    })
    .await;
    let mut live = topic.subscribe_session("draft").await.expect("live");
    let live = serde_json::to_value(live.recv().await.expect("live snapshot")).expect("wire");
    topic.close_session("draft").await.expect("close");
    let replay = topic.session_snapshot("draft").await.expect("replay");
    assert!(replay.nodes.values().all(|node| node.preview.is_none()));
    assert!(matches!(
        replay.nodes[&4].contexts.entries()[7].data,
        Kind::Message {
            updates: Some(_),
            ..
        }
    ));
    app.close_topic("work").await.expect("stop");
    let topic = app.open_topic("work").await.expect("recover topic");
    let mut page = topic.subscribe_session("draft").await.expect("history");
    let snapshot = serde_json::to_value(page.recv().await.expect("snapshot")).expect("wire");
    let topic_state = &snapshot["event"]["state"]["topics"]["work"];
    assert_eq!(
        topic_state["models_used"],
        json!([{"source":"one","name":"chat"},{"source":"two","name":"chat"}])
    );
    let records = topic_state["sessions"]["draft"]["records"]
        .as_array()
        .expect("records");
    let selected: Vec<_> = records
        .iter()
        .filter(|r| r["kind"] == "select")
        .map(|r| json!([r["node"], r["model"]]))
        .collect();
    assert_eq!(
        selected,
        [
            json!([1,{"source":"one","name":"chat"}]),
            json!([1,{"source":"two","name":"chat"}]),
            json!([4,{"source":"two","name":"chat"}]),
            json!([5,{"source":"two","name":"chat"}]),
        ]
    );
    assert_eq!(
        topic_state["sessions"]["draft"]["nodes"]["1"]["model"],
        json!({"source":"two","name":"chat"})
    );
    let ids = |state: &Value| {
        state["event"]["state"]["topics"]["work"]["sessions"]["draft"]["records"]
            .as_array()
            .expect("records")
            .iter()
            .map(|entry| entry["id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&live),
        ids(&snapshot),
        "selection and child creation must replay in publication order"
    );
    let public = snapshot.to_string();
    let log = fs::read_to_string(dirs.session_file("work", "draft")).expect("read log");
    for secret in [
        "original-key",
        "rotated-key",
        "replacement-key",
        "restored-key",
        "temperature",
    ] {
        assert!(!log.contains(secret));
        assert!(!public.contains(secret));
    }
    app.shutdown().await;
}

#[tokio::test]
async fn provider_failures_do_not_expose_response_bodies_in_events_or_history() {
    client::get().expect("HTTP client");
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listen");
    model(&dirs, &listener, "one", "private-key", 0.1);
    let mut app = Allocator::open(dirs.clone(), Default::default()).expect("allocator");
    let topic = app.create_topic("work", tmp.path()).await.expect("topic");
    let agent = topic.open_session("draft").await.expect("agent");
    let mut stream = topic.subscribe_session("draft").await.expect("subscribe");
    agent.enqueue(None, task("first")).await.expect("task");
    let (mut socket, _) = request(&listener, "private-key").await;
    let body = "provider echoed private-key";
    let response = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket
        .write_all(response.as_bytes())
        .await
        .expect("response");
    timeout(WAIT, async {
        loop {
            let entry = serde_json::to_value(stream.recv().await.expect("live")).expect("wire");
            assert!(!entry.to_string().contains("private-key"));
            if entry["event"]["event"]["context"]["to"] == "done" {
                break;
            }
        }
    })
    .await
    .expect("finished");
    app.shutdown().await;
    let history = fs::read_to_string(dirs.session_file("work", "draft")).expect("log");
    assert!(history.contains("401"));
    assert!(!history.contains("private-key"));
}
