use agent::context::Kind;
use agent::handler::{Agent, AgentOptions};
use agent::router::Router;
use agent::tree::{Node, Phase, TokenUsage};
use ai::{AdapterType, Content, Message, Model, Role, Tools, Usage};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::timeout;

async fn stream_reply(listener: &TcpListener, delta: Value, usage: Usage) {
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
    let request: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(request["stream_options"]["include_usage"], true);

    let mut chunk = json!({
        "id":"r", "object":"chat.completion.chunk", "created":1, "model":"chat",
        "choices":[{"index":0, "delta":delta}]
    });
    let mut reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {chunk}\n\n"
    );
    chunk["choices"] = json!([]);
    chunk["usage"] = json!({
        "prompt_tokens":usage.input_tokens,
        "completion_tokens":usage.output_tokens,
        "total_tokens":usage.input_tokens + usage.output_tokens,
        "prompt_tokens_details":{
            "cached_tokens":usage.cached_input_tokens,
            "cache_write_tokens":usage.cache_write_tokens
        }
    });
    reply.push_str(&format!("data: {chunk}\n\ndata: [DONE]\n\n"));
    reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
}

fn message_usage(node: &Node) -> Vec<(Role, Option<Usage>)> {
    node.contexts()
        .entries()
        .iter()
        .filter(|entry| entry.node == node.id())
        .filter_map(|entry| match &entry.data {
            Kind::Message { data, .. } => Some((data.role, data.meta.usage)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn streamed_usage_stays_with_each_model_message_across_delegation_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut model = Model::new(
        "demo",
        "chat",
        "",
        AdapterType::OpenAICompletion,
        format!("http://{}", listener.local_addr().unwrap()),
        "local-test",
    );
    model.config = Some([("stream".to_owned(), json!(true))].into_iter().collect());
    let mut router = Router::new();
    router.model(model).unwrap();
    let Tools::Function(tool) = router.tools().remove(0);
    let (agent, handle) = Agent::new(AgentOptions {
        router,
        session: path.clone(),
        cancel: Default::default(),
    });
    let mut events = handle.subscribe();
    let runner = tokio::spawn(agent.run());

    let previous = Usage {
        input_tokens: 1000,
        output_tokens: 80,
        ..Usage::default()
    };
    let initial = Usage {
        input_tokens: 8000,
        output_tokens: 500,
        cached_input_tokens: Some(0),
        cache_write_tokens: Some(512),
    };
    let delegated = Usage {
        input_tokens: 4000,
        output_tokens: 300,
        cached_input_tokens: Some(3000),
        cache_write_tokens: None,
    };
    let resumed = Usage {
        input_tokens: 10000,
        output_tokens: 1000,
        cached_input_tokens: Some(8000),
        cache_write_tokens: Some(0),
    };
    let verify = |nodes: &[Node]| {
        let [root, child] = nodes else {
            panic!("expected a root and one child");
        };
        assert_eq!(child.parent(), Some(root.id()));
        for node in nodes {
            for entry in node.model_replies() {
                let model = entry.model_run().unwrap();
                assert!(model.is_llm);
                assert_eq!(&model.id, node.model().unwrap());
            }
        }
        let usage = root.usage();
        assert_eq!(usage.model_calls, 3);
        assert_eq!(usage.measured_calls, 3);
        assert_eq!(usage.input_tokens, 19_000);
        assert_eq!(usage.output_tokens, 1_580);
        assert_eq!(usage.cached_input_tokens, None);
        assert_eq!(usage.net_tokens, None);
        let usage = child.usage();
        assert_eq!(usage.model_calls, 1);
        assert_eq!(usage.cache_hit_rate, Some(0.75));
        assert_eq!(usage.uncached_input_tokens, Some(1_000));
        assert_eq!(usage.net_tokens, Some(1_300));
        let usage = TokenUsage::collect(nodes);
        assert_eq!(usage.model_calls, 4);
        assert_eq!(usage.total_tokens, 24_880);
        assert!(child.contexts().entries().iter().any(|entry| {
            entry.node == root.id()
                && entry
                    .message_data()
                    .is_some_and(|message| message.meta.usage == Some(previous))
        }));
        assert_eq!(
            message_usage(root),
            [
                (Role::User, None),
                (Role::Assistant, Some(previous)),
                (Role::User, None),
                (Role::Assistant, Some(initial)),
                (Role::Tool, None),
                (Role::Assistant, Some(resumed)),
            ]
        );
        assert_eq!(
            message_usage(child),
            [(Role::User, None), (Role::Assistant, Some(delegated))]
        );
    };
    let call = json!({"tool_calls":[{
        "index":0, "id":"call_1", "type":"function",
        "function":{
            "name":tool.name,
            "arguments":json!({"params":[Content::new_text("child task")],"options":{"fork":true}}).to_string()
        }
    }]});
    utils::client::get().expect("initialize the HTTP client before timing requests");
    timeout(Duration::from_secs(10), async {
        let setup = Message::new(Role::User, vec![Content::new_text("background")]);
        handle.enqueue(None, setup).await.unwrap();
        stream_reply(&listener, json!({"content":"ready"}), previous).await;
        loop {
            match events.recv().await.unwrap().data {
                Kind::Phase { to: Phase::Done } => break,
                Kind::Fault { error } => panic!("unexpected fault: {error}"),
                _ => {}
            }
        }
        let input = Message::new(Role::User, vec![Content::new_text("delegate")]);
        handle.enqueue(None, input).await.unwrap();
        stream_reply(&listener, call, initial).await;
        stream_reply(&listener, json!({"content":"child result"}), delegated).await;
        stream_reply(&listener, json!({"content":"final"}), resumed).await;
        loop {
            match events.recv().await.unwrap().data {
                Kind::Message { data, .. } if data.content == [Content::new_text("final")] => break,
                Kind::Fault { error } => panic!("unexpected fault: {error}"),
                _ => {}
            }
        }
        verify(&handle.snapshot().await.unwrap());
        handle.shutdown();
        runner.await.unwrap();
    })
    .await
    .expect("the root finishes after the delegated model returns");
    verify(&Agent::read_snapshot(&path));
}
