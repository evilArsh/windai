use async_trait::async_trait;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use wind_agent::error::Result;
use wind_agent::handler::{Agent, AgentOptions};
use wind_agent::router::{Route, RouteSource, Router};
use wind_agent::tools::{McpCaller, Spec};
use wind_agent::tree::event::TreeEvent;
use wind_ai::{AdapterType, Content, Message, Model, Role};

struct Echo(mpsc::UnboundedSender<Value>);

#[async_trait]
impl McpCaller for Echo {
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        assert_eq!(name, "read");
        self.0.send(args.clone()).unwrap();
        Ok(args)
    }

    async fn list_tools(&self) -> Result<Vec<Spec>> {
        Ok(vec![Spec {
            name: "read".into(),
            description: "read a file".into(),
            parameters: Some(json!({"type":"object", "required":["params"], "properties":{"params":{"type":"string"}}}).try_into().unwrap()),
        }])
    }
}

async fn exchange(listener: &TcpListener, message: Value) -> Value {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((header, value)) = line.split_once(':')
            && header.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut bytes = vec![0; length.unwrap()];
    reader.read_exact(&mut bytes).await.unwrap();
    let response = json!({"id":"test","object":"chat.completion","created":1,"model":"chat","choices":[{"index":0,"message":message,"finish_reason":"stop"}]}).to_string();
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response).as_bytes()).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn capability_approval_shows_its_contents_and_runs_the_child() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = Model::new(
        "chat",
        AdapterType::OpenAICompletion,
        format!("http://{}", listener.local_addr().unwrap()),
        "test",
    );
    let server = tokio::spawn(async move {
        let request = json!({
            "role": "assistant",
            "tool_calls": [{
                "id": "c1",
                "type": "function",
                "function": {
                    "name": "chat",
                    "arguments": r#"{"params":[{"kind":"text","content":"2+2"}],"approval":true}"#
                }
            }]
        });
        let parent = exchange(&listener, request).await;
        let child = exchange(&listener, json!({"role": "assistant", "content": "4"})).await;
        let resumed = exchange(&listener, json!({"role": "assistant", "content": "done"})).await;
        (parent, child, resumed)
    });

    let mut router = Router::new("chat");
    router
        .replace(
            RouteSource::Host,
            vec![Route::capability("chat", "chat capability", model)],
        )
        .unwrap();
    let agent = Agent::start(AgentOptions {
        router,
        cancel: Default::default(),
    });
    let mut events = agent.subscribe();
    agent
        .enqueue(
            None,
            Message::new(Role::User, vec![Content::new_text("answer it")]),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        let mut approved = false;
        loop {
            match events.recv().await.unwrap() {
                TreeEvent::ApprovalRequested {
                    node,
                    task_id,
                    route,
                    args,
                } => {
                    assert!(!approved);
                    assert_eq!((task_id.as_str(), route.as_str()), ("c1", "chat"));
                    assert_eq!(args, json!([{"kind": "text", "content": "2+2"}]));
                    agent.approve(node, task_id.as_str()).await.unwrap();
                    approved = true;
                }
                TreeEvent::Sealed { .. } => break,
                _ => (),
            }
        }
        assert!(approved);
        let (parent, child, resumed) = server.await.unwrap();
        assert_eq!(parent["tools"].as_array().unwrap().len(), 1);
        assert_eq!(
            child["messages"],
            json!([{"role": "user", "content": "2+2"}])
        );
        assert!(
            resumed["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    message["role"] == "tool"
                        && message["tool_call_id"] == "c1"
                        && message["content"] == "\"4\""
                })
        );
    })
    .await
    .expect("capability approval must run the child and resume the parent");
    agent.shutdown();
}

#[tokio::test]
async fn mod_tool_receives_the_exact_arguments_displayed_for_approval() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = Model::new(
        "chat",
        AdapterType::OpenAICompletion,
        format!("http://{}", listener.local_addr().unwrap()),
        "test",
    );
    let server = tokio::spawn(async move {
        let message = json!({"role":"assistant", "tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":r#"{"params":{"params":"a.txt"},"approval":true}"#}}]});
        let first = exchange(&listener, message).await;
        let second = exchange(&listener, json!({"role":"assistant","content":"done"})).await;
        (first, second)
    });

    let (calls, mut received) = mpsc::unbounded_channel();
    let mut router = Router::new("chat");
    let mut chat = Route::capability("chat", "chat capability", model);
    chat.visible = false;
    router.replace(RouteSource::Host, vec![chat]).unwrap();
    let mut tools = Route::discover_mcp(Arc::new(Echo(calls))).await.unwrap();
    tools[0].approval = true;
    router
        .replace(RouteSource::Mod("files".into()), tools)
        .unwrap();
    let agent = Agent::start(AgentOptions {
        router,
        cancel: Default::default(),
    });
    let mut events = agent.subscribe();
    agent
        .enqueue(
            None,
            Message::new(Role::User, vec![Content::new_text("read the file")]),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        let mut approved = false;
        loop {
            match events.recv().await.unwrap() {
                TreeEvent::ApprovalRequested {
                    node,
                    task_id,
                    route,
                    args,
                } => {
                    assert!(!approved);
                    assert_eq!((task_id.as_str(), route.as_str()), ("c1", "read"));
                    assert_eq!(args, json!({"params":"a.txt"}));
                    assert!(received.try_recv().is_err());
                    assert!(
                        agent
                            .register_routes(RouteSource::Mod("files".into()), vec![])
                            .await
                            .is_err()
                    );
                    agent.approve(node, task_id.as_str()).await.unwrap();
                    agent.approve(node, task_id.as_str()).await.unwrap();
                    assert_eq!(received.recv().await.unwrap(), args);
                    approved = true;
                }
                TreeEvent::Sealed { .. } => break,
                _ => (),
            }
        }
        assert!(approved);
        assert!(received.try_recv().is_err());
        let (first, second) = server.await.unwrap();
        assert_eq!(first["tools"].as_array().unwrap().len(), 1);
        assert_eq!(
            first.pointer("/tools/0/function/parameters/properties/approval/type"),
            Some(&json!("boolean"))
        );
        assert_eq!(
            first.pointer("/tools/0/function/parameters/properties/params/properties/params/type"),
            Some(&json!("string"))
        );
        assert!(
            second["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["role"] == "tool" && message["tool_call_id"] == "c1")
        );
    })
    .await
    .expect("tool call and parent continuation must finish");
    agent.shutdown();
}
