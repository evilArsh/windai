use agent::context::{Context, Kind, ModelId};
use agent::handler::Agent;
use agent::tree::{Node, Phase};
use ai::{AdapterType, Content, Message, Role};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::net::Ipv4Addr;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::time::timeout;
use topic::{Allocator, TopicError, TopicEvent, TopicHandle};
use utils::{client, dirs::AppDirs};

const WAIT: Duration = Duration::from_secs(20);

fn open(dirs: AppDirs) -> Allocator {
    let registry = guide::AppRegistry::builtin(module_builtin::registry()).unwrap();
    let (allocator, _) = registry.open(dirs, Default::default()).unwrap();
    allocator
}

fn model(dirs: &AppDirs, listener: &TcpListener, source: &str, key: &str, temperature: f64) {
    write_model(
        dirs,
        listener,
        source,
        key,
        json!({
            "name":"chat", "config":{"stream":false},
            "rule":[{"kind":"set","path":"temperature","value":temperature}]
        }),
    );
}

fn write_model(dirs: &AppDirs, listener: &TcpListener, source: &str, key: &str, model: Value) {
    let dir = dirs.mod_root(source);
    fs::create_dir_all(dir.join("models")).expect("models");
    fs::write(
        dir.join("mod.json"),
        json!({"name":source,"version":"1","default_enabled":true}).to_string(),
    )
    .expect("manifest");
    let file = json!({
        "provider":"test_host","adapter":"openai_completion","api_key":key,"base_url":format!("http://{}",listener.local_addr().expect("address")),
        "models":[model]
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

fn chat(source: &str) -> ModelId {
    ModelId {
        source: source.into(),
        name: "chat".into(),
    }
}

fn latest_model(node: &Node) -> Option<&ModelId> {
    node.latest_model_reply().and_then(Context::model)
}

fn model_tools(body: &Value) -> Vec<&str> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .filter(|name| name.starts_with("agent_m_"))
        .collect()
}

fn task(text: &str) -> Message {
    Message::new(Role::User, vec![Content::new_text(text)])
}

#[tokio::test]
async fn topic_config_reaches_each_model_before_its_rules_and_request_overrides_are_local() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    for (source, mappings) in [
        (
            "one",
            json!({"low":{"reasoning_effort":"low"}, "high":{"reasoning_effort":"high"}}),
        ),
        (
            "two",
            json!({"low":{"thinking_budget":4096}, "high":{"thinking_budget":32768}}),
        ),
    ] {
        write_model(
            &dirs,
            &listener,
            source,
            source,
            json!({
                "name":"chat", "config":{"stream":false, "reason":"medium"},
                "rule":[{"kind":"map_value","path":"reason","mappings":mappings,"remove_source":true}]
            }),
        );
    }
    let mut app = open(dirs);
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    topic.set_models([chat("one")].into()).await.unwrap();
    let config = |level: &str| [("reason".into(), json!(level))].into_iter().collect();
    topic.update_config(config("low")).await.unwrap();
    let agent = topic.open_session("draft").await.unwrap();
    let mut events = agent.subscribe();
    agent.enqueue(None, task("first"), None).await.unwrap();
    let (socket, first) = request(&listener, "one").await;
    assert_eq!(first["reasoning_effort"], "low");
    assert!(first.get("reason").is_none());

    topic
        .set_models([chat("one"), chat("two")].into())
        .await
        .unwrap();
    topic.update_config(config("high")).await.unwrap();
    let skills = |id| {
        call(
            id,
            "skills_m__builtin_m_skills_m_list",
            json!({"params":{}}),
        )
    };
    reply(socket, vec![skills("first-scan")]).await;
    let (socket, resumed) = request(&listener, "one").await;
    assert_eq!(resumed["reasoning_effort"], "high");
    assert!(resumed.get("reason").is_none());
    reply(
        socket,
        vec![call(
            "child",
            "agent_m_two_m_model_m_chat",
            json!({"params":[Content::new_text("child")]}),
        )],
    )
    .await;
    let (socket, child) = request(&listener, "two").await;
    assert_eq!(child["thinking_budget"], 32768);
    assert!(child.get("reason").is_none() && child.get("reasoning_effort").is_none());

    topic.update_config(config("low")).await.unwrap();
    reply(socket, vec![]).await;
    let (socket, parent) = request(&listener, "one").await;
    assert_eq!(parent["reasoning_effort"], "low");
    reply(socket, vec![]).await;
    let done = |e: &Context| e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done });
    event(&mut events, done).await;
    agent
        .enqueue(None, task("override"), Some(config("high")))
        .await
        .unwrap();
    let (socket, overridden) = request(&listener, "one").await;
    assert_eq!(overridden["reasoning_effort"], "high");
    reply(socket, vec![skills("second-scan")]).await;
    let (socket, next) = request(&listener, "one").await;
    assert_eq!(next["reasoning_effort"], "low");
    reply(socket, vec![]).await;
    event(&mut events, done).await;
    app.close_topic("work").await.unwrap();
    let topic = app.open_topic("work").await.unwrap();
    assert_eq!(topic.snapshot().await.unwrap().config["reason"], "low");
    app.shutdown().await;
}

#[tokio::test]
async fn context_window_refreshes_in_the_topic_snapshot_and_stays_out_of_requests() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    model(&dirs, &listener, "one", "key", 0.1);
    let path = dirs.mod_root("one").join("models").join("local.json");
    let mut provider: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut app = open(dirs);
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    assert!(
        topic.snapshot().await.unwrap().models[0]
            .context_window
            .is_none()
    );
    for (value, expected) in [(json!("1m"), "1m"), (json!(128000), "128000")] {
        provider["models"][0]["context_window"] = value;
        fs::write(&path, provider.to_string()).unwrap();
        app.rescan().await.unwrap();
        let snapshot = topic.snapshot().await.unwrap();
        assert_eq!(snapshot.models[0].id, chat("one"));
        assert_eq!(snapshot.models[0].adapter, AdapterType::OpenAICompletion);
        assert_eq!(snapshot.models[0].context_window.as_deref(), Some(expected));
    }
    let agent = topic.open_session("draft").await.unwrap();
    let mut events = agent.subscribe();
    agent.enqueue(None, task("hello"), None).await.unwrap();
    let (socket, body) = request(&listener, "key").await;
    assert!(body.get("context_window").is_none());
    assert_eq!(body["temperature"], 0.1);
    reply(socket, vec![]).await;
    event(&mut events, |entry| {
        matches!(entry.data, Kind::Phase { to: Phase::Done })
    })
    .await;

    provider["adapter"] = json!("deepseek_ocr");
    fs::write(&path, provider.to_string()).unwrap();
    app.rescan().await.unwrap();
    let snapshot = topic.snapshot().await.unwrap();
    assert_eq!(snapshot.models[0].adapter, AdapterType::DeepSeekOcr);
    assert!(snapshot.models[0].context_window.is_none());
    app.shutdown().await;
}

#[tokio::test]
async fn continuations_reload_models_and_sync_resources_when_consuming_queued_tasks() {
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
    let mut app = open(dirs.clone());
    let work = tmp.path().join("A2");
    fs::create_dir(&work).expect("topic directory");
    let topic = app.create_topic("work", &work).await.expect("topic");
    let agent = topic.open_session("draft").await.expect("agent");
    let mut events = agent.subscribe();
    agent
        .enqueue(None, task("first"), None)
        .await
        .expect("task");
    let state = topic.snapshot().await.unwrap();
    let unavailable = state.models.iter().find(|m| m.id == chat("two")).unwrap();
    assert!(unavailable.enabled && !unavailable.available);
    let (socket, initial) = request(&listener, "original-key").await;
    assert_eq!(model_tools(&initial), ["agent_m_one_m_model_m_chat"]);
    assert_eq!(initial["temperature"], 0.1);
    assert_eq!(initial["messages"][0]["role"], "system");
    assert!(
        initial["messages"][0]["content"]
            .as_str()
            .expect("prompt")
            .contains(">A1</instructions>")
    );
    let cwd = format!(
        "<CurrentWorkDirectory>{}</CurrentWorkDirectory>",
        work.canonicalize().expect("canonical directory").display()
    );
    assert!(
        initial["messages"][0]["content"]
            .as_str()
            .expect("system")
            .contains(&cwd)
    );
    assert_eq!(initial["messages"][1]["content"], "first");
    assert!(!initial.to_string().contains("prompt_meta"));
    reply(
        socket,
        vec![call(
            "read",
            "fs_m__builtin_m_fs_m_read",
            json!({"params":{"path":tmp.path().join("example.txt")},"options":{"approval":true}}),
        )],
    )
    .await;
    let approval = event(&mut events, |e| matches!(e.data, Kind::Approve { .. })).await;
    let turn = approval.by_turn.clone().expect("calling turn");
    agent
        .enqueue(None, task("queued"), None)
        .await
        .expect("queue");
    model(&dirs, &listener, "one", "rotated-key", 0.3);
    app.rescan().await.expect("rotate");
    fs::write(prompts.join("style.md"), "A2").expect("second");
    app.rescan().await.expect("change");
    agent.approve(approval.node, "read").await.expect("approve");
    let (socket, continued) = request(&listener, "rotated-key").await;
    assert_eq!(continued["temperature"], 0.3);
    let messages = &continued["messages"];
    assert_eq!(messages.as_array().expect("messages").len(), 5);
    assert_eq!(messages[0], initial["messages"][0]);
    assert_eq!(messages[3]["role"], "tool");
    assert!(
        messages[3]["content"]
            .as_str()
            .expect("result")
            .contains("workspace-text")
    );
    let check_update = |message: &Value, prompt: &str, task: &str| {
        assert_eq!(message["role"], "user");
        let parts = message["content"].as_array().expect("reminder and task");
        assert_eq!(parts.len(), 2);
        assert!(
            parts[0]["text"]
                .as_str()
                .expect("reminder")
                .contains(&format!(">{prompt}</instructions>"))
        );
        assert_eq!(parts[1]["text"], task);
    };
    check_update(&messages[4], "A2", "queued");
    reply(
        socket,
        vec![call(
            "skills",
            "skills_m__builtin_m_skills_m_list",
            json!({"params":{},"options":{"approval":true}}),
        )],
    )
    .await;
    let approval = event(&mut events, |e| matches!(e.data, Kind::Approve { .. })).await;
    assert_eq!(approval.by_turn.as_ref(), Some(&turn));
    fs::write(prompts.join("style.md"), "A3").expect("third");
    model(&dirs, &listener, "one", "", 0.1);
    model(&dirs, &listener, "two", "replacement-key", 0.9);
    app.rescan().await.expect("disable");
    agent
        .approve(approval.node, "skills")
        .await
        .expect("approve");
    let (socket, fallback) = request(&listener, "replacement-key").await;
    assert_eq!(fallback["temperature"], 0.9);
    assert_eq!(fallback["messages"].as_array().unwrap().len(), 7);
    assert_eq!(fallback["messages"][4], messages[4]);
    assert!(
        !fallback["messages"]
            .to_string()
            .contains(">A3</instructions>")
    );
    model(&dirs, &listener, "one", "restored-key", 0.5);
    app.rescan().await.expect("restore original");
    reply(socket, vec![]).await;

    event(&mut events, |e| {
        e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done })
    })
    .await;
    agent
        .enqueue(None, task("dispatch"), None)
        .await
        .expect("next turn");
    let (socket, next) = request(&listener, "replacement-key").await;
    check_update(&next["messages"][8], "A3", "dispatch");
    let child = |id: &str, fork: bool| {
        call(
            id,
            "agent_m_two_m_model_m_chat",
            json!({"options":{"fork":fork},"params":[Content::new_text(id)]}),
        )
    };
    reply(socket, vec![child("fork", true), child("fresh", false)]).await;
    let mut sizes = Vec::new();
    for _ in 0..2 {
        let (socket, body) = request(&listener, "replacement-key").await;
        let messages = body["messages"].as_array().expect("history");
        sizes.push(messages.len());
        assert_eq!(
            messages[0]["content"]
                .as_str()
                .expect("system")
                .matches(&cwd)
                .count(),
            1
        );
        if messages.len() == 2 {
            assert!(
                messages[0]["content"]
                    .as_str()
                    .expect("full")
                    .contains(">A3</instructions>")
            );
            assert_eq!(messages[1]["content"], "fresh");
        } else {
            assert_eq!(&messages[..8], &next["messages"].as_array().unwrap()[..8]);
            check_update(&messages[8], "A3", "fork");
        }
        reply(socket, vec![]).await;
    }
    sizes.sort();
    assert_eq!(sizes, [2, 9]);
    let (socket, _) = request(&listener, "replacement-key").await;
    reply(socket, vec![]).await;
    event(&mut events, |e| {
        e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done })
    })
    .await;
    app.close_topic("work").await.expect("stop");
    let topic = app.open_topic("work").await.expect("recover topic");
    let restored = topic.open_session("draft").await.expect("restore session");
    let nodes = restored.snapshot().await.expect("history");
    let root = nodes.iter().find(|node| node.id() == 1).expect("root");
    assert_eq!(latest_model(root), Some(&chat("two")));
    let first_turn = root.contexts().turn(&turn);
    assert_eq!(first_turn.len(), 7);
    assert_eq!(first_turn[0].model(), Some(&chat("one")));
    assert_eq!(first_turn[3].model(), Some(&chat("one")));
    assert_eq!(first_turn[6].model(), Some(&chat("two")));
    assert_eq!(
        first_turn[3].message_data().unwrap().content.last(),
        Some(&Content::new_text("queued"))
    );
    let log = fs::read_to_string(dirs.session_file("work", "draft")).expect("read log");
    for secret in [
        "original-key",
        "rotated-key",
        "replacement-key",
        "restored-key",
        "temperature",
    ] {
        assert!(!log.contains(secret));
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
    let mut app = open(dirs.clone());
    let topic = app.create_topic("work", tmp.path()).await.expect("topic");
    let agent = topic.open_session("draft").await.expect("agent");
    let mut stream = agent.subscribe();
    agent
        .enqueue(None, task("first"), None)
        .await
        .expect("task");
    let (mut socket, _) = request(&listener, "private-key").await;
    let pending = agent.node(1).await.unwrap();
    assert_eq!(pending.current_turn()[0].model(), Some(&chat("one")));
    assert!(pending.latest_model_reply().is_none());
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
            let entry = stream.recv().await.expect("live");
            assert!(
                !serde_json::to_string(&entry)
                    .expect("context")
                    .contains("private-key")
            );
            if matches!(entry.data, Kind::Phase { to: Phase::Done }) {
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
    let restored = Agent::read_snapshot(&dirs.session_file("work", "draft"));
    let root = &restored[0];
    assert_eq!(root.current_turn()[0].model(), Some(&chat("one")));
    assert!(root.turn_output().unwrap().model().is_none());
    assert!(root.latest_model_reply().is_none());
    assert_eq!(root.spawn().unwrap().tool.source, "one");
}

#[tokio::test]
async fn model_approval_dispatches_only_the_selected_model() {
    client::get().expect("HTTP client");
    let tmp = TempDir::new().expect("temp");
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listen");
    model(&dirs, &listener, "one", "original", 0.1);
    model(&dirs, &listener, "two", "", 0.9);
    let mut app = open(dirs.clone());
    let topic = app.create_topic("work", tmp.path()).await.expect("topic");
    let agent = topic.open_session("review").await.expect("agent");
    let mut events = agent.subscribe();
    agent
        .enqueue(None, task("delegate"), None)
        .await
        .expect("task");
    let (socket, first) = request(&listener, "original").await;
    let name = "agent_m_one_m_model_m_chat";
    let definition = first["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|decl| decl["function"]["name"] == name)
        .expect("model declaration");
    let properties = &definition["function"]["parameters"]["properties"];
    assert!(properties.get("mode").is_none());
    assert_eq!(
        properties["options"]["properties"]["approval"]["type"],
        "boolean"
    );
    let delegate = |id: &str| {
        call(
            id,
            name,
            json!({
                "params":[Content::new_text(id)], "options":{"approval":true,"fork":true}
            }),
        )
    };
    reply(socket, vec![delegate("first")]).await;
    let waiting = event(
        &mut events,
        |entry| matches!(&entry.data,Kind::Approve {call_id,..} if call_id == "first"),
    )
    .await;
    let pending = agent.node(waiting.node).await.unwrap();
    assert_eq!(pending.current_turn()[0].model(), Some(&chat("one")));
    assert!(pending.latest_model_reply().is_none());
    agent
        .approve(waiting.node, "first")
        .await
        .expect("approve first");
    let (socket, child) = request(&listener, "original").await;
    assert_eq!(
        child["messages"]
            .as_array()
            .expect("messages")
            .last()
            .expect("input")["content"],
        "first"
    );
    reply(socket, vec![]).await;
    let (socket, _) = request(&listener, "original").await;
    reply(socket, vec![delegate("second")]).await;
    let waiting = event(
        &mut events,
        |entry| matches!(&entry.data,Kind::Approve {call_id,..} if call_id == "second"),
    )
    .await;
    model(&dirs, &listener, "one", "", 0.1);
    model(&dirs, &listener, "two", "replacement", 0.9);
    app.rescan().await.expect("switch available model");
    agent
        .approve(waiting.node, "second")
        .await
        .expect("approve second");
    let (socket, parent) = request(&listener, "replacement").await;
    let result = parent["messages"]
        .as_array()
        .expect("parent history")
        .last()
        .expect("tool result");
    assert_eq!(result["role"], "tool");
    assert_eq!(result["tool_call_id"], "second");
    assert!(
        result["content"]
            .as_str()
            .expect("failure")
            .contains("approved model is unavailable")
    );
    reply(socket, vec![]).await;
    app.shutdown().await;
}

#[tokio::test]
async fn delegated_models_are_never_substituted_on_launch_or_continuation() {
    client::get().unwrap();
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    model(&dirs, &listener, "one", "key", 0.1);
    model(&dirs, &listener, "two", "key", 0.9);
    let mut app = open(dirs);
    let topic = app.create_topic("work", tmp.path()).await.unwrap();

    for session in ["launch", "continuation"] {
        topic
            .set_models([chat("one"), chat("two")].into())
            .await
            .unwrap();
        let agent = topic.open_session(session).await.unwrap();
        agent.enqueue(None, task("delegate"), None).await.unwrap();
        let (socket, parent) = request(&listener, "key").await;
        let (root, child) = if parent["temperature"] == 0.1 {
            ("one", "two")
        } else {
            ("two", "one")
        };
        let delegate = call(
            "child",
            &format!("agent_m_{child}_m_model_m_chat"),
            json!({"params": [Content::new_text("subtask")]}),
        );
        let (socket, next) = if session == "continuation" {
            reply(socket, vec![delegate]).await;
            let (socket, delegated) = request(&listener, "key").await;
            assert_ne!(delegated["temperature"], parent["temperature"]);
            assert_eq!(model_tools(&delegated), model_tools(&parent));
            (
                socket,
                call(
                    "skills",
                    "skills_m__builtin_m_skills_m_list",
                    json!({"params": {}}),
                ),
            )
        } else {
            (socket, delegate)
        };
        topic.set_models([chat(root)].into()).await.unwrap();
        reply(socket, vec![next]).await;
        let (socket, resumed) = request(&listener, "key").await;
        let result = resumed["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(result["role"], "tool", "{session}");
        assert_eq!(result["tool_call_id"], "child", "{session}");
        assert!(
            result["content"]
                .as_str()
                .unwrap()
                .contains("model is unavailable")
        );
        reply(socket, vec![]).await;
    }
    app.shutdown().await;
}

#[tokio::test]
async fn first_request_declares_all_enabled_models_and_never_changes_the_scope() {
    client::get().unwrap();
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    for source in ["one", "two"] {
        model(&dirs, &listener, source, "private-key", 0.1);
    }
    let mut app = open(dirs.clone());
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    let initial = topic.snapshot().await.unwrap();
    assert_eq!(initial.models.len(), 2);
    assert!(
        initial
            .models
            .iter()
            .all(|model| model.enabled && model.available)
    );
    let public = serde_json::to_string(&initial).unwrap();
    for secret in ["private-key", "127.0.0.1", "temperature"] {
        assert!(!public.contains(secret));
    }
    let meta = fs::read(dirs.topic_meta("work")).unwrap();
    let mut events = topic.subscribe().await.unwrap();
    let agent = topic.open_session("a").await.unwrap();
    agent.enqueue(None, task("choose"), None).await.unwrap();
    let (socket, body) = request(&listener, "private-key").await;
    assert_eq!(
        model_tools(&body),
        ["agent_m_one_m_model_m_chat", "agent_m_two_m_model_m_chat"]
    );
    reply(socket, vec![]).await;
    let picked = timeout(WAIT, async {
        loop {
            let TopicEvent::Agent { context, .. } = events.recv().await.unwrap() else {
                panic!("selecting a model must not trigger a resource change");
            };
            if context
                .message_data()
                .is_some_and(|m| m.role.is_assistant())
                && let Some(model) = context.model()
            {
                return model.clone();
            }
        }
    })
    .await
    .unwrap();
    app.close_topic("work").await.unwrap();
    assert_eq!(fs::read(dirs.topic_meta("work")).unwrap(), meta);

    let topic = app.open_topic("work").await.unwrap();
    let restored = topic.open_session("a").await.unwrap();
    let sibling = topic.open_session("b").await.unwrap();
    assert_eq!(
        latest_model(&restored.snapshot().await.unwrap()[0]),
        Some(&picked)
    );
    let manual = if picked == chat("one") { "two" } else { "one" };
    let mut stream = topic.subscribe().await.unwrap();
    topic.set_models([chat(manual)].into()).await.unwrap();
    assert!(matches!(
        stream.recv().await,
        Ok(TopicEvent::ResourcesChanged)
    ));
    topic.set_models([chat(manual)].into()).await.unwrap();
    assert!(matches!(
        topic.set_models([chat("other")].into()).await,
        Err(TopicError::UnknownModel(_))
    ));
    assert!(matches!(
        stream.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    for handle in [&restored, &sibling] {
        let mut events = handle.subscribe();
        handle.enqueue(None, task("manual"), None).await.unwrap();
        let (socket, body) = request(&listener, "private-key").await;
        assert_eq!(
            model_tools(&body),
            [format!("agent_m_{manual}_m_model_m_chat")]
        );
        reply(socket, vec![]).await;
        let input = event(&mut events, |entry| {
            entry.message_data().is_some_and(|m| m.role.is_user())
        })
        .await;
        assert_eq!(input.model(), Some(&chat(manual)));
        let response = event(&mut events, |entry| {
            entry.message_data().is_some_and(|m| m.role.is_assistant())
        })
        .await;
        assert_eq!(response.model(), Some(&chat(manual)));
    }
    app.shutdown().await;
}

async fn enabled(topic: &TopicHandle) -> BTreeSet<ModelId> {
    topic
        .snapshot()
        .await
        .unwrap()
        .models
        .into_iter()
        .filter(|model| model.enabled)
        .map(|model| model.id)
        .collect()
}

#[tokio::test]
async fn a_disabled_model_stays_disabled_while_new_models_default_to_enabled() {
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    for source in ["one", "two"] {
        model(&dirs, &listener, source, "private-key", 0.1);
    }
    let mut app = open(dirs.clone());
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    topic.set_models([chat("one")].into()).await.unwrap();
    topic.set_mod_enabled("two", false).await.unwrap();
    topic.set_models(BTreeSet::new()).await.unwrap();
    topic.set_mod_enabled("two", true).await.unwrap();
    assert!(enabled(&topic).await.is_empty());
    app.unload("two").await.unwrap();
    topic.set_models([chat("one")].into()).await.unwrap();
    app.close_topic("work").await.unwrap();
    model(&dirs, &listener, "three", "key", 0.1);
    app.rescan().await.unwrap();
    let topic = app.open_topic("work").await.unwrap();
    assert_eq!(enabled(&topic).await, [chat("one")].into());
    topic.set_mod_enabled("three", true).await.unwrap();
    assert_eq!(enabled(&topic).await, [chat("one"), chat("three")].into());

    let new = add_model(&dirs, "two");
    app.rescan().await.unwrap();
    assert_eq!(
        enabled(&topic).await,
        [chat("one"), chat("three"), new].into()
    );
    app.shutdown().await;
}

fn add_model(dirs: &AppDirs, source: &str) -> ModelId {
    let path = dirs.mod_root(source).join("models").join("local.json");
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    file["models"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"extra"}));
    fs::write(path, file.to_string()).unwrap();
    ModelId {
        source: source.into(),
        name: "extra".into(),
    }
}

#[tokio::test]
async fn disabling_all_models_blocks_execution_and_failed_writes_preserve_routing() {
    client::get().unwrap();
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    model(&dirs, &listener, "one", "one-key", 0.1);
    model(&dirs, &listener, "two", "two-key", 0.1);
    let mut app = open(dirs.clone());
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    topic.set_models(BTreeSet::new()).await.unwrap();
    app.close_topic("work").await.unwrap();
    let topic = app.open_topic("work").await.unwrap();
    let state = topic.snapshot().await.unwrap();
    assert_eq!(state.models.len(), 2);
    assert!(state.models.iter().all(|m| !m.enabled && m.available));
    let agent = topic.open_session("a").await.unwrap();
    agent
        .enqueue(None, task("no fallback"), None)
        .await
        .unwrap();
    let nodes = agent.snapshot().await.unwrap();
    assert!(nodes[0].phase().is_done());
    assert!(nodes[0].current_turn()[0].model().is_none());
    assert!(latest_model(&nodes[0]).is_none());
    assert!(
        nodes[0]
            .contexts()
            .messages()
            .last()
            .unwrap()
            .clone()
            .to_text()
            .contains("no model can serve")
    );
    topic.set_models([chat("one")].into()).await.unwrap();
    fs::rename(
        dirs.topic_meta("work"),
        dirs.topic_dir("work").join("saved"),
    )
    .unwrap();
    fs::create_dir(dirs.topic_meta("work")).unwrap();
    assert!(topic.set_models([chat("two")].into()).await.is_err());
    assert_eq!(enabled(&topic).await, [chat("one")].into());
    agent.enqueue(None, task("restored"), None).await.unwrap();
    let (socket, body) = request(&listener, "one-key").await;
    assert_eq!(model_tools(&body), ["agent_m_one_m_model_m_chat"]);
    reply(socket, vec![]).await;
    app.shutdown().await;
}

#[tokio::test]
async fn model_manages_a_mod_in_its_topic_and_observes_the_changes_on_the_next_call() {
    fn result(request: &Value, id: &str) -> Value {
        let message = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["tool_call_id"] == id)
            .unwrap_or_else(|| panic!("missing result for {id}"));
        assert_eq!(message["role"], "tool");
        serde_json::from_str(message["content"].as_str().unwrap()).unwrap()
    }
    let qualified = |host: &str, name: &str| format!("{host}_m__builtin_m_{host}_m_{name}");
    let tool = |host: &str, name: &str, params: Value| {
        call(name, &qualified(host, name), json!({"params":params}))
    };
    client::get().unwrap();
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path().join("data"));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    model(&dirs, &listener, "one", "private-provider-token", 0.2);
    let mut registry = guide::AppRegistry::builtin(module_builtin::registry()).unwrap();
    registry
        .register_page("library", "Library guide", "Example")
        .unwrap();
    let (mut app, guides) = registry.open(dirs.clone(), Default::default()).unwrap();
    let topic = app.create_topic("work", tmp.path()).await.unwrap();
    let agent = topic.open_session("draft").await.unwrap();
    let mut events = agent.subscribe();
    agent
        .enqueue(None, task("create a Mod"), None)
        .await
        .unwrap();
    let (socket, first) = request(&listener, "private-provider-token").await;
    let initial = vec![
        tool("runtime", "environment", json!({})),
        tool("nodes", "identity", json!({})),
        tool("guide", "list", json!({})),
        tool("guide", "read", json!("mods")),
        tool("guide", "read_rule", json!({"source":"one","model":"chat"})),
        tool("topic", "inspect", json!({})),
    ];
    for entry in &initial {
        assert!(
            first["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["function"]["name"] == entry["function"]["name"])
        );
    }
    for (host, name) in [
        ("guide", "read"),
        ("guide", "read_mod"),
        ("topic", "enable_mod"),
        ("topic", "disable_mod"),
        ("topic", "create_session"),
        ("topic", "open_session"),
        ("topic", "close_session"),
        ("topic", "session_status"),
    ] {
        let full_name = qualified(host, name);
        let definition = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["function"]["name"] == full_name)
            .unwrap();
        let params = &definition["function"]["parameters"]["properties"]["params"];
        assert_eq!(params["type"], "string", "{full_name}");
    }
    let prompt = first["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("<OsVersion>") && prompt.contains("<Architecture>"));
    assert!(!prompt.contains("<cwd>"));
    assert!(prompt.contains("guide/list") && !prompt.contains("rule_syntax"));
    reply(socket, initial).await;

    let (socket, second) = request(&listener, "private-provider-token").await;
    assert!(!second.to_string().contains("private-provider-token"));
    assert_eq!(
        result(&second, "identity")["session"]["session_id"],
        "draft"
    );
    let pages = result(&second, "list");
    assert_eq!(pages, json!(guides.index()));
    assert_eq!(pages["mods"], "Mod format");
    assert_eq!(pages["library"], "Library guide");
    let page = result(&second, "read");
    assert_eq!(page, json!(guides.read("mods").unwrap()));
    assert_eq!(page["content"]["roots"]["models"], "models");
    assert_eq!(result(&second, "environment")["TopicId"], "work");
    assert_eq!(result(&second, "inspect")["enabled_mods"], json!(["one"]));
    let draft = json!({
        "name":"library",
        "files":{"mod.json":json!({"name":"library","version":"1","default_enabled":false}).to_string()},
        "revision":null
    });
    let change = result(&second, "read_rule");
    assert_eq!(change["source"], "one");
    assert_eq!(change["model"], "chat");
    reply(
        socket,
        vec![
            tool(
                "guide",
                "preview_rule",
                json!({"change":change,"body":{"temperature":0.8}}),
            ),
            tool("guide", "install", draft),
        ],
    )
    .await;

    let (socket, third) = request(&listener, "private-provider-token").await;
    let preview = result(&third, "preview_rule");
    assert_eq!(preview["before"]["temperature"], 0.8);
    assert_eq!(preview["after"]["temperature"], 0.2);
    let installed = result(&third, "install");
    assert_eq!(installed["manifest"]["name"], "library");
    assert!(installed.get("id").is_none());
    assert!(
        !topic
            .snapshot()
            .await
            .unwrap()
            .enabled_mods
            .contains("library")
    );
    reply(
        socket,
        vec![
            tool("guide", "read_mod", json!("library")),
            tool("topic", "enable_mod", json!("library")),
        ],
    )
    .await;

    let (socket, fourth) = request(&listener, "private-provider-token").await;
    let files = result(&fourth, "read_mod");
    assert_eq!(files["name"], "library");
    assert!(files.get("id").is_none());
    assert!(
        topic
            .snapshot()
            .await
            .unwrap()
            .enabled_mods
            .contains("library")
    );
    reply(socket, vec![tool("topic", "disable_mod", json!("library"))]).await;

    let (socket, last) = request(&listener, "private-provider-token").await;
    assert!(!last.to_string().contains("private-provider-token"));
    assert!(
        !topic
            .snapshot()
            .await
            .unwrap()
            .enabled_mods
            .contains("library")
    );
    assert!(dirs.mod_root("library").join("mod.json").is_file());
    reply(socket, vec![]).await;
    event(&mut events, |entry| {
        entry.node == 1 && matches!(entry.data, Kind::Phase { to: Phase::Done })
    })
    .await;
    app.shutdown().await;
}
