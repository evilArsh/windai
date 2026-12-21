use agent::context::{Context, Kind, StopReason, TurnId};
use agent::handler::{Agent, AgentHandle, AgentOptions, CancelStatus};
use agent::log::{Log, fold};
use agent::router::Router;
use agent::tools::{AgentCaller, SEPARATOR, SessionIdentity, ToolId};
use agent::tree::{Outcome, Phase, is_busy};
use ai::{AdapterType, Body, Content, Message, Model, Role, Tools, adapter_of};
use async_stream::try_stream;
use schemars::{Schema, schema_for};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tools::{
    CallCtx, Capability, Tool, ToolCapabilities, ToolChunk, ToolDelta, ToolHost, ToolRequest,
    ToolStream,
};

const WAIT: Duration = Duration::from_secs(10);

struct Session {
    handle: AgentHandle,
    events: broadcast::Receiver<Context>,
    runner: JoinHandle<()>,
}

impl Session {
    fn open(path: &Path, router: Router) -> Self {
        utils::client::get().expect("initialize the HTTP client before timing requests");
        let (agent, handle) = Agent::new(AgentOptions {
            source: Arc::new(router),
            session: path.into(),
            cancel: Default::default(),
        });
        let events = handle.subscribe();
        Self {
            handle,
            events,
            runner: tokio::spawn(agent.with_session("my-topic", "my-session").run()),
        }
    }

    async fn until(&mut self, matches: impl Fn(&Context) -> bool) -> Context {
        timeout(WAIT, async {
            loop {
                let event = self.events.recv().await.unwrap();
                if matches(&event) {
                    return event;
                }
                if let Kind::Fault { error, .. } = &event.data {
                    panic!("unexpected fault on node {}: {error}", event.node);
                }
            }
        })
        .await
        .expect("expected session event before timeout")
    }

    async fn close(self) {
        self.handle.shutdown();
        timeout(WAIT, self.runner).await.unwrap().unwrap();
    }
}

fn text(role: Role, value: &str) -> Message {
    Message::new(role, vec![Content::new_text(value)])
}

fn router(listener: &TcpListener, stream: bool) -> Router {
    model_router(listener, stream, "chat")
}

fn model_router(listener: &TcpListener, stream: bool, name: &str) -> Router {
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut model = Model::new(
        "demo",
        "test_host",
        name,
        "",
        AdapterType::OpenAICompletion,
        url,
        "local-test",
    );
    model.config = Some(
        [(String::from("stream"), json!(stream))]
            .into_iter()
            .collect(),
    );
    model.rule_str = Some(r#"[{"kind":"set","path":"temperature","value":0.25}]"#.into());
    let mut router = Router::new();
    router.tool_host(Arc::new(guide::AgentTools)).unwrap();
    router.model(model).unwrap();
    router
}

async fn next_request(listener: &TcpListener) -> (TcpStream, Value) {
    timeout(WAIT, async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut length = None;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; length.expect("JSON request has a content length")];
        reader.read_exact(&mut body).await.unwrap();
        (reader.into_inner(), serde_json::from_slice(&body).unwrap())
    })
    .await
    .expect("agent sends the model request before timeout")
}

async fn complete(mut socket: TcpStream, message: Value, reason: &str) {
    let body = json!({"id":"r", "created":1, "object":"chat.completion", "model":"chat",
        "usage":{"prompt_tokens":20, "completion_tokens":4, "total_tokens":24,
            "prompt_tokens_details":{"cached_tokens":7, "cache_write_tokens":2}},
        "choices":[{"index":0, "finish_reason":reason, "message":message}]})
    .to_string();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(reply.as_bytes()).await.unwrap();
}

const CATALOG_SERVER: &str = "warehouse-inventory-and-product-availability-service";

struct Lookup {
    schema: Mutex<Schema>,
    caller: Mutex<Option<Arc<AgentCaller>>>,
}

impl Lookup {
    fn new() -> Self {
        Self {
            schema: Mutex::new(schema_for!(u32)),
            caller: Mutex::default(),
        }
    }
}

impl ToolHost for Lookup {
    fn source(&self) -> &str {
        "catalog"
    }
    fn list_tools(&self) -> Vec<Tool> {
        vec![Tool {
            source: "demo".into(),
            server_name: CATALOG_SERVER.into(),
            tool_name: "lookup".into(),
            description: String::new(),
            input: Some(self.schema.lock().unwrap().clone()),
            capabilities: ToolCapabilities::NONE.with(Capability::Approval),
        }]
    }
    fn call(&self, request: ToolRequest, ctx: CallCtx) -> ToolStream<'_> {
        Box::pin(try_stream! {
            assert_eq!((request.source.as_str(), request.server_name.as_str(), ctx.call_id.as_str()), ("demo", CATALOG_SERVER, "c7"));
            let session = ctx.extensions.get::<SessionIdentity>().unwrap();
            assert_eq!(session.session_id, "my-session");
            let actor = ctx.extensions.get::<AgentCaller>().unwrap();
            assert_eq!(actor.session(), Some(session.as_ref()));
            assert_eq!(actor.node_id(), 1);
            assert_eq!(actor.executor_id(), ctx.node);
            *self.caller.lock().unwrap() = Some(actor);
            yield ToolChunk::Delta(ToolDelta::Text {text: "volatile-tick".into()});
            yield ToolChunk::Finish(json!({"operation":request.tool_name,"item":request.arguments}));
        })
    }
}

fn lookup_name(request: &Value) -> &str {
    let suffix = format!("{SEPARATOR}lookup");
    let name = request["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .find(|name| name.ends_with(&suffix))
        .expect("lookup declaration");
    assert!(name.len() <= 64 && name.len() > suffix.len());
    name
}

#[tokio::test]
async fn queued_inputs_and_config_reach_the_model_even_when_the_log_cannot_open() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut model = Model::new(
        "demo",
        "test_host",
        "chat",
        "",
        AdapterType::OpenAICompletion,
        format!("http://{}", listener.local_addr().unwrap()),
        "local-test",
    );
    model.config = json!({"stream":false, "temperature":0.75, "top_p":0.9})
        .as_object()
        .cloned();
    model.rule_str = Some(
        json!([
            {"kind":"when","cond":{"and":[{"eq":["$ctx.provider","test_host"]},{"eq":["$ctx.config.temperature",0.25]}]},
              "then":[{"kind":"set", "path":"seed","value":25}]},
            {"kind":"map_value","path":"reason","mappings":{
                "high":{"reasoning_effort":"high"},
                "low":{"reasoning_effort":"low"}
            },"default":{},"remove_source":true}
        ])
        .to_string(),
    );
    let mut router = Router::new();
    router.tool_host(Arc::new(guide::AgentTools)).unwrap();
    router.model(model).unwrap();
    let mut session = Session::open(&file.path().join("session.jsonl"), router);
    let config = |value, reason: &str| {
        json!({"temperature":value, "reason":reason})
            .as_object()
            .cloned()
    };
    let check = |body: &Value, temperature: f64, reason: Value| {
        assert_eq!(body["stream"], false);
        assert!(body.get("provider").is_none());
        assert!(body.get("stream_options").is_none());
        assert_eq!(body["top_p"], 0.9);
        assert_eq!(body["temperature"], temperature);
        assert_eq!(body["seed"].as_i64(), (temperature == 0.25).then_some(25));
        assert_eq!(body["reasoning_effort"], reason);
        assert!(body.get("reason").is_none());
    };
    session
        .handle
        .enqueue(None, text(Role::User, "one"), config(0.25, "high"))
        .await
        .unwrap();
    let (socket, first) = next_request(&listener).await;
    check(&first, 0.25, json!("high"));
    session
        .handle
        .append_prompt(None, text(Role::User, "user prefix"))
        .await
        .unwrap();
    session
        .handle
        .enqueue(None, text(Role::User, "two"), config(0.25, "low"))
        .await
        .unwrap();
    session
        .handle
        .enqueue(
            None,
            text(Role::User, "additional input"),
            json!({"temperature":0.5}).as_object().cloned(),
        )
        .await
        .unwrap();
    let call = node_call("id", "identity", json!({}));
    complete(
        socket,
        json!({"role":"assistant","tool_calls":[call]}),
        "tool_calls",
    )
    .await;
    let (socket, continuation) = next_request(&listener).await;
    check(&continuation, 0.5, json!("low"));
    let messages = continuation["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1]["tool_calls"][0]["id"], "id");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(tool_reply(&continuation, "id")["node_id"], 1);
    assert_eq!(messages[3]["role"], "user");
    assert_eq!(
        messages[3]["content"],
        json!([
            {"type":"text","text":"user prefix"},
            {"type":"text","text":"two"},
            {"type":"text","text":"additional input"}
        ])
    );
    complete(
        socket,
        json!({"role":"assistant","tool_calls":[node_call("second", "identity", json!({}))]}),
        "tool_calls",
    )
    .await;
    let (socket, next) = next_request(&listener).await;
    check(&next, 0.75, Value::Null);
    assert_eq!(next["messages"][3], messages[3]);
    let answer = json!({"role":"assistant","content":"done"});
    session
        .handle
        .enqueue(None, text(Role::User, "three"), None)
        .await
        .unwrap();
    complete(socket, answer, "stop").await;
    let (socket, restored) = next_request(&listener).await;
    check(&restored, 0.75, Value::Null);
    complete(
        socket,
        json!({"role":"assistant","content":"restored"}),
        "stop",
    )
    .await;
    session
        .until(|e| {
            e.message_data().is_some_and(|m| {
                m.role.is_assistant() && m.content == [Content::new_text("restored")]
            })
        })
        .await;
    session
        .until(|e| e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    session.close().await;
}

#[tokio::test]
async fn schema_changes_during_approval_are_reported_as_tool_results() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listen");
    let dir = tempfile::tempdir().expect("temp");
    let mut router = router(&listener, false);
    let lookup = Arc::new(Lookup::new());
    router.tool_host(lookup.clone()).expect("register lookup");
    let mut session = Session::open(&dir.path().join("session.jsonl"), router);
    session
        .handle
        .enqueue(None, text(Role::User, "Find 7"), None)
        .await
        .expect("input");
    let (socket, first) = next_request(&listener).await;
    let call = json!({"type":"function","id":"c7","function":{"name":lookup_name(&first),"arguments":r#"{"params":7,"options":{"approval":true}}"#}});
    complete(
        socket,
        json!({"role":"assistant","tool_calls":[call]}),
        "tool_calls",
    )
    .await;
    let approval = session
        .until(|e| matches!(e.data, Kind::Approve { .. }))
        .await;
    *lookup.schema.lock().unwrap() = schema_for!(String);
    session
        .handle
        .approve(approval.node, "c7")
        .await
        .expect("approve");
    session
        .until(|e| {
            e.node == approval.node
                && matches!(&e.data,Kind::Fault{error} if error.contains("invalid tool params"))
        })
        .await;
    let (socket, next) = next_request(&listener).await;
    assert_eq!(lookup_name(&next), lookup_name(&first));
    let result = &next["messages"][2];
    assert_eq!(result["role"], "tool");
    assert_eq!(result["tool_call_id"], "c7");
    assert!(
        result["content"]
            .as_str()
            .expect("error result")
            .contains("invalid tool params")
    );
    complete(
        socket,
        json!({"role":"assistant","content":"Please use a text identifier"}),
        "stop",
    )
    .await;
    session
        .until(|e| e.node != approval.node && matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    session.close().await;
}

#[tokio::test]
async fn approved_tool_result_reaches_the_next_model_request_and_survives_restart() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut router = router(&listener, false);
    let lookup = Arc::new(Lookup::new());
    router.tool_host(lookup.clone()).expect("register lookup");
    let mut session = Session::open(&path, router.clone());
    session
        .handle
        .append_prompt(None, text(Role::System, "Use the catalog"))
        .await
        .unwrap();
    session
        .handle
        .enqueue(None, text(Role::User, "Find 7"), None)
        .await
        .unwrap();

    let (socket, first) = next_request(&listener).await;
    assert_eq!(first["temperature"], 0.25);
    assert_eq!(
        first["messages"],
        json!([{"role":"system","content":"Use the catalog"},{"role":"user","content":"Find 7"}])
    );
    let name = lookup_name(&first);
    let call = json!({"type":"function","id":"c7","function":{"name":name,"arguments":r#"{"params":7,"options":{"approval":true}}"#}});
    complete(
        socket,
        json!({"role":"assistant","tool_calls":[call]}),
        "tool_calls",
    )
    .await;

    let approval = session
        .until(|e| matches!(e.data, Kind::Approve { .. }))
        .await;
    let Kind::Approve {
        call_id,
        tool,
        args,
        options,
    } = approval.data
    else {
        unreachable!()
    };
    assert!(options.approval);
    let canonical = ToolId::new("catalog", "demo", CATALOG_SERVER, "lookup");
    assert!(ToolId::from_full_name(name).is_none());
    assert_eq!(tool, canonical);
    assert_eq!((call_id.as_str(), args), ("c7", json!(7)));
    *lookup.schema.lock().unwrap() = schema_for!(u64);
    session
        .handle
        .approve(approval.node, call_id)
        .await
        .unwrap();
    let tick = session
        .until(|e| matches!(&e.data, Kind::ToolDelta { call_id, .. } if call_id == "c7"))
        .await;
    assert_eq!(tick.node, approval.node);
    assert_eq!(tick.turn_id, approval.turn_id);
    assert_eq!(tick.by_turn, approval.by_turn);
    assert!(!tick.should_record() && !tick.is_request_context());
    let (socket, next) = next_request(&listener).await;
    let expired = lookup.caller.lock().unwrap().take().unwrap();
    assert_eq!(
        expired.cancel(2).await.unwrap().status,
        CancelStatus::StaleCaller
    );
    assert!(!next.to_string().contains("volatile-tick"));
    assert!(
        !fs::read_to_string(&path)
            .expect("log")
            .contains("volatile-tick")
    );
    let messages = next["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[2]["tool_calls"], json!([call]));
    assert_eq!(messages[3]["role"], "tool");
    assert_eq!(messages[3]["tool_call_id"], "c7");
    assert_eq!(
        serde_json::from_str::<Value>(messages[3]["content"].as_str().unwrap()).unwrap(),
        json!({"operation":"lookup","item":7})
    );
    complete(
        socket,
        json!({"role":"assistant","content":"Found 7"}),
        "stop",
    )
    .await;
    session
        .until(|e| e.node != approval.node && matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    session.close().await;

    assert!(expired.snapshot().await.is_err());
    let mut reopened = Session::open(&path, router);
    reopened
        .handle
        .enqueue(None, text(Role::User, "Next item"), None)
        .await
        .unwrap();
    let (socket, after_restart) = next_request(&listener).await;
    assert_eq!(lookup_name(&after_restart), name);
    let history = after_restart["messages"].as_array().unwrap();
    assert_eq!(&history[..4], messages);
    assert_eq!(
        &history[4..],
        [
            json!({"role":"assistant","content":"Found 7"}),
            json!({"role":"user","content":"Next item"})
        ]
    );
    complete(
        socket,
        json!({"role":"assistant","content":"Ready"}),
        "stop",
    )
    .await;
    reopened
        .until(|e| matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    reopened.close().await;
    let records = Log::read(&path);
    let nodes = fold(records);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[1].spawn().unwrap().tool, canonical);
    let dispatch = approval.by_turn.as_ref().unwrap();
    assert_ne!(dispatch, nodes[0].turn_id());
    assert_ne!(dispatch, &approval.turn_id);
    assert_eq!(nodes[1].turn_id(), &approval.turn_id);
    assert_eq!(nodes[1].by_turn(), Some(dispatch));
    let history = nodes[0].contexts();
    assert_eq!(history.turn(dispatch).len(), 4);
    assert_eq!(
        history.tool_request(dispatch, "c7").unwrap().id,
        history.turn(dispatch)[1].id
    );
    assert!(history.tool_request(nodes[0].turn_id(), "c7").is_none());
    assert!(nodes.iter().all(|node| node.phase() == Phase::Done));
    assert_eq!(
        nodes[0]
            .contexts()
            .last_message()
            .and_then(Context::message_data)
            .unwrap()
            .content,
        [Content::new_text("Ready")]
    );
}

#[tokio::test]
async fn reopening_keeps_partial_tool_batches_visible_without_sending_or_replaying_them() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.jsonl");
    let mut router = router(&listener, false);
    let lookup = Arc::new(Lookup::new());
    router.tool_host(lookup.clone()).unwrap();
    let name = router
        .tools()
        .into_iter()
        .map(|Tools::Function(f)| f.name)
        .find(|name| name.ends_with("lookup"))
        .unwrap();
    let turn = TurnId::generate();
    let calls = ["saved", "c7"].map(|id| Content::new_tool_req(id, &name, Some(r#"{"params":7}"#)));
    let mut log = Log::open(&path);
    for data in [
        Kind::Spawn {
            parent: None,
            data: None,
        },
        Kind::message(text(Role::User, "Find 7")),
        Kind::message_with(
            Message::new(Role::Assistant, calls.to_vec()),
            StopReason::ToolCalls,
        ),
        Kind::message(Message::new(
            Role::Tool,
            vec![Content::new_tool_result("saved", json!(7))],
        )),
        Kind::message(text(Role::Assistant, "Found 7")),
    ] {
        log.append(&Context::new(1, turn.clone(), data)).unwrap();
    }
    drop(log);

    let mut session = Session::open(&path, router);
    let root = session.handle.node(1).await.unwrap();
    let entries = root.contexts().entries();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[1].message_data().unwrap().content, calls);
    assert!(entries[2].message_data().unwrap().role.is_tool());

    let model = Model::new(
        "demo",
        "test_host",
        "chat",
        "",
        AdapterType::OpenAIResponses,
        "",
        "",
    );
    let Body::Json(body) = adapter_of(model.adapter)
        .body(&model, &root.contexts().messages(), None)
        .await
        .unwrap()
    else {
        panic!("expected JSON for the Responses API");
    };
    let input = body["input"].as_array().unwrap();
    assert_eq!(input.len(), 2);
    assert_eq!(input[0]["content"][0]["text"], "Find 7");
    assert_eq!(input[1]["content"][0]["text"], "Found 7");

    session
        .handle
        .enqueue(None, text(Role::User, "Next"), None)
        .await
        .unwrap();
    let (socket, request) = next_request(&listener).await;
    assert_eq!(
        request["messages"],
        json!([
            {"role":"user","content":"Find 7"},
            {"role":"assistant","content":"Found 7"},
            {"role":"user","content":"Next"}
        ])
    );
    complete(
        socket,
        json!({"role":"assistant","content":"Ready"}),
        "stop",
    )
    .await;
    session
        .until(|e| e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    assert_eq!(session.handle.snapshot().await.unwrap().len(), 1);
    assert!(lookup.caller.lock().unwrap().is_none());
    session.close().await;
}

async fn start_stream(socket: &mut TcpStream) {
    socket
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
}

async fn send_text(socket: &mut TcpStream, text: &str) {
    let chunk = json!({"id":"r", "created":1, "model":"chat", "object":"chat.completion.chunk", "choices":[{"index":0,"delta":{"content":text}}]});
    socket
        .write_all(format!("data: {chunk}\n\n").as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelling_an_open_stream_preserves_the_aborted_turn_on_the_next_request() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream.jsonl");
    let mut session = Session::open(&path, router(&listener, true));
    session
        .handle
        .enqueue(None, text(Role::User, "First"), None)
        .await
        .unwrap();
    let (mut socket, first) = next_request(&listener).await;
    assert_eq!(first["stream"], true);
    start_stream(&mut socket).await;
    for count in [2, 4] {
        let chunk = json!({"id":"r","created":1,"model":"chat","object":"chat.completion.chunk",
            "choices":[], "usage":{"prompt_tokens":8, "completion_tokens":count, "total_tokens":8+count,
            "prompt_tokens_details":{"cached_tokens":3}}});
        socket
            .write_all(format!("data: {chunk}\n\n").as_bytes())
            .await
            .unwrap();
    }
    send_text(&mut socket, "unfinished").await;
    let partial = session
        .until(|e| matches!(e.data, Kind::Delta { .. }))
        .await;
    let Kind::Delta { delta } = partial.data else {
        unreachable!()
    };
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0].content, Content::new_text("unfinished"));
    session.handle.cancel(partial.node).await.unwrap();
    session
        .until(|e| e.node == partial.node && matches!(e.data, Kind::Phase { to: Phase::Aborted }))
        .await;
    let interrupted = session.handle.node(partial.node).await.unwrap();
    assert!(
        interrupted
            .contexts()
            .last_message()
            .and_then(Context::message_data)
            .unwrap()
            .meta
            .is_empty()
    );
    let closed = timeout(WAIT, socket.read(&mut [0]))
        .await
        .expect("cancel closes the provider stream");
    match closed {
        Ok(bytes) => assert_eq!(bytes, 0),
        Err(error) => assert!(
            matches!(
                error.kind(),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ),
            "{error}"
        ),
    }
    session
        .handle
        .enqueue(None, text(Role::User, "Again"), None)
        .await
        .unwrap();
    let (mut next, request) = next_request(&listener).await;
    assert_eq!(
        request["messages"],
        json!([{"role":"user","content":"First"},{"role":"assistant","content":"aborted"},{"role":"user","content":"Again"}])
    );
    start_stream(&mut next).await;
    send_text(&mut next, "All ").await;
    send_text(&mut next, "done").await;
    next.shutdown().await.unwrap();
    let mut fragments = Vec::new();
    loop {
        let event = session
            .until(|e| matches!(e.data, Kind::Delta { .. } | Kind::Message { .. }))
            .await;
        match event.data {
            Kind::Delta { delta } => {
                fragments.extend(delta.into_iter().map(|block| (block.index, block.content)))
            }
            Kind::Message { data, .. } if data.role.is_assistant() => {
                assert_eq!(data.content, [Content::new_text("All done")]);
                break;
            }
            _ => (),
        }
    }
    assert_eq!(
        fragments,
        [
            (0, Content::new_text("All ")),
            (0, Content::new_text("done"))
        ]
    );
    session.close().await;
    let records = Log::read(&path);
    assert!(
        !records
            .iter()
            .any(|r| matches!(r.data, Kind::Delta { .. } | Kind::Phase { .. }))
    );
    let nodes = fold(records);
    let entries = nodes[0].contexts().entries();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[1].stop_reason(), Some(StopReason::Aborted));
    assert!(entries[1].message_data().unwrap().meta.is_empty());
    assert_eq!(entries[3].message_data().unwrap().meta.usage, None);
    assert_eq!(entries[1].turn_id, entries[0].turn_id);
    assert_ne!(entries[0].turn_id, entries[2].turn_id);
    assert_eq!(entries[3].turn_id, entries[2].turn_id);
    assert_eq!(nodes[0].phase(), Phase::Done);
}

fn node_call(id: &str, name: &str, params: Value) -> Value {
    json!({
        "id":id,"type":"function","function":{
            "name":format!("nodes_m__builtin_m_nodes_m_{name}"),
            "arguments":json!({"params":params}).to_string()
        }
    })
}

fn child_call(id: &str, options: Value) -> Value {
    json!({
        "id":id,"type":"function","function":{
            "name":"agent_m_demo_m_model_m_chat",
            "arguments":json!({"params":[Content::new_text("child")],"options":options}).to_string()
        }
    })
}

fn tool_reply(request: &Value, id: &str) -> Value {
    let message = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("missing call {id}"));
    serde_json::from_str(message["content"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn cancelled_approval_remains_in_the_next_child_request_after_restart() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    // Escaping the periods forces both the address and the model name to be shortened.
    let name = "chat.1.2.3.4.5.6.7.8.9.10.11.12";
    let id = ToolId::model("demo", name);
    let router = model_router(&listener, false, name);
    let mut session = Session::open(&path, router.clone());
    session
        .handle
        .enqueue(None, text(Role::User, "history"), None)
        .await
        .unwrap();
    let (socket, _) = next_request(&listener).await;
    complete(
        socket,
        json!({"role":"assistant", "content":"previous"}),
        "stop",
    )
    .await;
    session
        .until(|e| matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    session
        .handle
        .enqueue(None, text(Role::User, "delegate"), None)
        .await
        .unwrap();
    let (socket, request) = next_request(&listener).await;
    let alias = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .find(|name| ToolId::from_full_name(name).is_none())
        .unwrap();
    assert_eq!(alias.len(), 64);
    let mut call = child_call("pending", json!({"approval":true, "fork":true}));
    call["function"]["name"] = json!(alias);
    complete(
        socket,
        json!({"role":"assistant", "tool_calls":[call]}),
        "tool_calls",
    )
    .await;
    let approval = session
        .until(|e| matches!(e.data, Kind::Approve { .. }))
        .await;
    assert!(matches!(approval.data, Kind::Approve { tool, .. } if tool == id));
    let child = approval.node;
    let waiting = session.handle.node(child).await.unwrap();
    assert!(waiting.is_model() && waiting.job().is_none());
    assert_eq!(waiting.approval().unwrap().info.tool, id);
    assert_eq!(
        waiting.current_turn()[0].message_data(),
        Some(&text(Role::User, "child"))
    );
    assert_eq!(
        session.handle.cancel(child).await.unwrap().cancelled,
        [child]
    );
    let (socket, parent) = next_request(&listener).await;
    assert_eq!(
        parent["messages"][3]["tool_calls"][0]["function"]["name"],
        alias
    );
    assert_eq!(parent["messages"][4]["tool_call_id"], "pending");
    complete(
        socket,
        json!({"role":"assistant", "content":"stopped"}),
        "stop",
    )
    .await;
    session
        .until(|e| e.node == 1 && matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    session.close().await;

    let mut reopened = Session::open(&path, router);
    let restored = reopened.handle.node(child).await.unwrap();
    assert!(restored.is_model());
    assert_eq!(restored.spawn().unwrap().tool, id);
    reopened
        .handle
        .enqueue(Some(child), text(Role::User, "new task"), None)
        .await
        .unwrap();
    let (socket, next) = next_request(&listener).await;
    assert_eq!(next["model"], name);
    assert_eq!(
        next["messages"],
        json!([
            {"role":"user", "content":"history"},
            {"role":"assistant", "content":"previous"},
            {"role":"user", "content":"child"},
            {"role":"assistant", "content":"aborted"},
            {"role":"user", "content":"new task"}
        ])
    );
    complete(socket, json!({"role":"assistant","content":"done"}), "stop").await;
    reopened
        .until(|e| e.node == child && matches!(e.data, Kind::Phase { to: Phase::Done }))
        .await;
    reopened.close().await;
}

#[tokio::test]
async fn node_tools_observe_trusted_session_pending_background_calls_and_actual_cancellation() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tasks.jsonl");
    let mut session = Session::open(&path, router(&listener, false));
    let handle = session.handle.clone();
    assert_eq!(
        handle.cancel_task().await.unwrap().status,
        CancelStatus::Idle
    );
    handle
        .enqueue(None, text(Role::User, "inspect"), None)
        .await
        .unwrap();
    let (socket, _) = next_request(&listener).await;
    let calls = [
        child_call("later", json!({"approval":true, "mode":"background"})),
        node_call("who", "identity", json!({})),
        node_call("pending", "approvals", json!({})),
        node_call("wait", "wait", json!({"node_id":2, "timeout_ms":10})),
        node_call("inspect", "status", json!({"node_id":2})),
        node_call("subtree", "tree", json!({"node_id":2})),
        node_call("background", "background", json!({})),
        node_call("result", "result", json!({"node_id":2})),
        node_call("usage", "usage", json!({"node_id":1})),
        node_call(
            "models",
            "catalog",
            json!({"host_source":"agent","include_schema":true}),
        ),
    ];
    complete(
        socket,
        json!({"role":"assistant","tool_calls":calls}),
        "tool_calls",
    )
    .await;
    let (socket, next) = next_request(&listener).await;
    assert_eq!(
        tool_reply(&next, "later"),
        json!({"node_id":2,"background":true,"status":"suspended","call_id":"later"})
    );
    let who = tool_reply(&next, "who");
    assert_eq!(
        who["session"],
        json!({"topic_id":"my-topic","session_id":"my-session"})
    );
    assert_eq!(who["node_id"], 1);
    assert_eq!(who["parent_id"], Value::Null);
    assert_eq!(who["executor_id"], 3);
    assert_eq!(who["model"]["name"], "chat");
    let child = handle.node(2).await.unwrap();
    assert_eq!(
        json!(child.spawn().unwrap()),
        json!({
            "tool": {"host_source":"agent", "source":"demo", "server_name":"model", "tool_name":"chat"},
            "call_id": "later",
            "options": {"mode": "background", "approval": true, "fork": false}
        })
    );
    let status = tool_reply(&next, "inspect");
    assert_eq!(
        status,
        json!({
            "node_id": 2,
            "children": [],
            "phase": "suspended",
            "background": true,
            "created_at": child.created_at()
        })
    );
    for id in ["pending", "background", "subtree"] {
        assert_eq!(tool_reply(&next, id), json!([status]));
    }
    assert_eq!(tool_reply(&next, "wait")["timed_out"], true);
    let usage = json!({"input_tokens":20, "output_tokens":4, "cached_input_tokens":7, "cache_write_tokens":2});
    assert_eq!(tool_reply(&next, "usage"), usage);
    assert!(tool_reply(&next, "result")["outcome"].is_null());
    let catalog = tool_reply(&next, "models");
    assert_eq!(catalog["models"][0]["tool_name"], "chat");
    assert_eq!(catalog["models"][0]["adapter"], "openai_completion");
    assert!(catalog["models"][0]["parameters"].is_object());
    assert!(!catalog.to_string().contains("local-test"));

    let calls = [
        node_call("stop", "cancel", json!({"node_id":2})),
        node_call("self", "cancel", json!({"node_id":1})),
        node_call("missing", "cancel", json!({"node_id":9876})),
        node_call("latest", "usage", json!({})),
    ];
    complete(
        socket,
        json!({"role":"assistant","tool_calls":calls}),
        "tool_calls",
    )
    .await;
    let (socket, next) = next_request(&listener).await;
    assert_eq!(
        tool_reply(&next, "stop"),
        json!({"status":"cancelled","target":2,"cancelled":[2]})
    );
    assert_eq!(tool_reply(&next, "self")["status"], "forbidden");
    assert_eq!(tool_reply(&next, "missing")["status"], "not_found");
    assert_eq!(tool_reply(&next, "latest"), usage);
    assert_eq!(
        handle.cancel(2).await.unwrap().status,
        CancelStatus::AlreadyFinished
    );
    assert_eq!(
        handle
            .wait_background(2, Duration::ZERO)
            .await
            .unwrap()
            .task
            .outcome,
        Some(Outcome::Cancelled)
    );
    let abort = handle.cancel_task().await.unwrap();
    assert_eq!(abort.cancelled, [1]);
    drop(socket);
    assert!(!is_busy(&handle.snapshot().await.unwrap()));
    session
        .until(|entry| entry.node == 1 && matches!(entry.data, Kind::Phase { to: Phase::Aborted }))
        .await;
    session.close().await;
    assert_eq!(
        Agent::read_snapshot(&path)[1].outcome(),
        Some(Outcome::Cancelled)
    );
}

#[tokio::test]
async fn delegated_models_can_read_the_whole_tree_and_only_cancel_descendants() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let session = Session::open(&dir.path().join("tasks.jsonl"), router(&listener, false));
    let handle = session.handle.clone();
    handle
        .enqueue(None, text(Role::User, "delegate"), None)
        .await
        .unwrap();
    let (socket, _) = next_request(&listener).await;
    let calls = [
        child_call("child", json!({})),
        child_call("sibling", json!({"approval":true})),
    ];
    complete(
        socket,
        json!({"role":"assistant","tool_calls":calls}),
        "tool_calls",
    )
    .await;
    let (socket, _) = next_request(&listener).await;
    let calls = [
        child_call("pending", json!({"approval":true})),
        node_call("own", "cancel", json!({"node_id":4})),
        node_call("sibling", "cancel", json!({"node_id":3})),
        node_call("ancestor", "cancel", json!({"node_id":1})),
        node_call("current", "cancel", json!({"node_id":2})),
        node_call("executor", "cancel", json!({"node_id":9})),
        node_call("all", "tree", json!({})),
        node_call("who", "identity", json!({})),
        node_call("branch", "tree", json!({"node_id":2})),
    ];
    complete(
        socket,
        json!({"role":"assistant","tool_calls":calls}),
        "tool_calls",
    )
    .await;
    let (_socket, next) = next_request(&listener).await;
    assert_eq!(tool_reply(&next, "own")["status"], "cancelled");
    for id in ["sibling", "ancestor", "current", "executor"] {
        assert_eq!(tool_reply(&next, id)["status"], "forbidden");
    }
    let tree = tool_reply(&next, "all");
    assert_eq!(tree.as_array().unwrap().len(), 12);
    assert_eq!(tree[0]["children"], json!([2, 3]));
    assert_eq!(tree[0]["phase"], "awaiting");
    assert_eq!(tree[2]["phase"], "suspended");
    assert!(tree[4].get("spawn").is_none());
    let node = handle
        .node(tree[4]["node_id"].as_i64().unwrap())
        .await
        .unwrap();
    let spawn = node.spawn().unwrap();
    assert!(!spawn.tool.is_model());
    assert_eq!(spawn.call_id(), Some("own"));
    assert!(json!(spawn).get("params").is_none());
    let branch = tool_reply(&next, "branch");
    let ids: Vec<_> = branch
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["node_id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [2, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    let who = tool_reply(&next, "who");
    assert_eq!(who["node_id"], 2);
    assert_eq!(who["parent_id"], 1);
    assert_eq!(handle.cancel_task().await.unwrap().cancelled, [1, 2, 3]);
    assert!(!is_busy(&handle.snapshot().await.unwrap()));
    session.close().await;
}

#[tokio::test]
async fn idle_shutdown_checks_live_jobs_and_detached_approvals_in_the_event_loop() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::open(&dir.path().join("idle.jsonl"), router(&listener, false));
    let handle = session.handle.clone();
    handle
        .enqueue(None, text(Role::User, "start"), None)
        .await
        .unwrap();
    assert!(!handle.shutdown_if_idle().await.unwrap());
    let (socket, _) = next_request(&listener).await;
    let child = child_call("pending", json!({"mode":"background","approval":true}));
    complete(
        socket,
        json!({"role":"assistant","tool_calls":[child]}),
        "tool_calls",
    )
    .await;
    let (socket, _) = next_request(&listener).await;
    complete(
        socket,
        json!({"role":"assistant", "content":"Done"}),
        "stop",
    )
    .await;
    session
        .until(|entry| entry.node == 1 && matches!(entry.data, Kind::Phase { to: Phase::Done }))
        .await;
    assert!(!handle.shutdown_if_idle().await.unwrap());
    assert!(!handle.is_stopped());
    assert!(is_busy(&handle.snapshot().await.unwrap()));
    let (report, waiting) = tokio::join!(handle.cancel_task(), handle.wait_background(2, WAIT));
    assert_eq!(report.unwrap().cancelled, [2]);
    let waiting = waiting.unwrap();
    assert!(!waiting.timed_out);
    assert_eq!(waiting.task.outcome, Some(Outcome::Cancelled));
    assert!(handle.shutdown_if_idle().await.unwrap());
    assert!(handle.is_stopped());
    assert!(
        handle
            .enqueue(None, text(Role::User, "late"), None)
            .await
            .is_err()
    );
    session.close().await;
}
