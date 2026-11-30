use async_trait::async_trait;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use wind_agent::error::Result;
use wind_agent::handler::{Agent, AgentOptions};
use wind_agent::router::{Capability, Router};
use wind_agent::tools::{Tool, ToolHost};
use wind_agent::tree::event::TreeEvent;
use wind_ai::{AdapterType, Content, Message, Model, Role};

struct ReadHost {
    tool: Tool,
    calls: mpsc::UnboundedSender<Value>,
}

#[async_trait]
impl ToolHost for ReadHost {
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        assert_eq!(name, "read");
        self.calls.send(args.clone()).unwrap();
        Ok(args)
    }

    fn list_tools(&self) -> Vec<Tool> {
        vec![self.tool.clone()]
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        (self.tool.name == name).then_some(&self.tool)
    }
}

fn read_host(input: Value) -> (Arc<ReadHost>, mpsc::UnboundedReceiver<Value>) {
    let (calls, receiver) = mpsc::unbounded_channel();
    (
        Arc::new(ReadHost {
            tool: read_tool(input),
            calls,
        }),
        receiver,
    )
}

fn read_tool(input: Value) -> Tool {
    Tool {
        name: "read".into(),
        description: "read a file".into(),
        input: Some(input.try_into().unwrap()),
        mode: true,
        fork: false,
        approval: true,
    }
}

fn text_schema() -> Value {
    json!({
        "type": "object",
        "required": ["params"],
        "properties": {"params": {"type": "string"}},
    })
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

fn model(base_url: String) -> Model {
    Model::new("chat", AdapterType::OpenAICompletion, base_url, "test")
}

fn chat_capability(model: Model) -> Capability {
    Capability {
        name: "chat".into(),
        description: "chat capability".into(),
        model,
    }
}

#[tokio::test]
async fn capability_approval_shows_its_contents_and_runs_the_child() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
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

    let mut router = Router::new();
    router
        .capability(chat_capability(model(base_url.clone())))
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
async fn a_replaced_host_serves_the_call_once_the_approval_arrives() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let message = json!({"role":"assistant", "tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":r#"{"params":{"params":"a.txt"},"approval":true}"#}}]});
        let first = exchange(&listener, message).await;
        let second = exchange(&listener, json!({"role":"assistant","content":"done"})).await;
        (first, second)
    });

    let (old, _old_calls) = read_host(text_schema());
    let (new, mut new_calls) = read_host(text_schema());
    let mut router = Router::new();
    router
        .capability(chat_capability(model(base_url.clone())))
        .unwrap()
        .mcp(Some(old));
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
                    agent.set_mcp(Some(new.clone())).await.unwrap();
                    agent.approve(node, task_id.as_str()).await.unwrap();
                    assert_eq!(new_calls.recv().await.unwrap(), args);
                    approved = true;
                }
                TreeEvent::Sealed { .. } => break,
                _ => (),
            }
        }
        assert!(approved);
        let (first, second) = server.await.unwrap();
        let names: Vec<&str> = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["chat", "read"]);
        assert_eq!(
            first.pointer("/tools/1/function/parameters/properties/approval/type"),
            Some(&json!("boolean"))
        );
        assert_eq!(
            first.pointer("/tools/1/function/parameters/properties/params/properties/params/type"),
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
    .expect("the replaced host must serve the approved call");
    agent.shutdown();
}

#[tokio::test]
async fn an_incompatible_replacement_fails_the_call_before_the_host_runs() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let message = json!({"role":"assistant", "tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":r#"{"params":{"params":"a.txt"},"approval":true}"#}}]});
        let first = exchange(&listener, message).await;
        let second = exchange(&listener, json!({"role":"assistant","content":"done"})).await;
        (first, second)
    });

    let (replacement, mut replacement_calls) = read_host(json!({
        "type": "object",
        "required": ["params"],
        "properties": {"params": {"type": "integer"}},
    }));
    let mut router = Router::new();
    router
        .capability(chat_capability(model(base_url.clone())))
        .unwrap()
        .mcp(Some(Arc::new(ReadHost {
            tool: read_tool(text_schema()),
            calls: mpsc::unbounded_channel().0,
        })));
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
        loop {
            match events.recv().await.unwrap() {
                TreeEvent::ApprovalRequested { node, task_id, .. } => {
                    agent.set_mcp(Some(replacement.clone())).await.unwrap();
                    agent.approve(node, task_id.as_str()).await.unwrap();
                }
                TreeEvent::Sealed { .. } => break,
                _ => (),
            }
        }
        assert!(replacement_calls.try_recv().is_err());
        let (_, second) = server.await.unwrap();
        let failure = second["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == "c1")
            .expect("the failure must reach the parent as a tool result");
        assert!(
            failure["content"]
                .as_str()
                .unwrap()
                .contains("invalid tool params"),
            "{failure}"
        );
    })
    .await
    .expect("an incompatible host must fail the call without running it");
    agent.shutdown();
}
