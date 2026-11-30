use super::rule::{apply_rules, context_of, rules_of};
use super::{Lines, Task, TaskContext};
use crate::block::{BlockAbsorb, BlockDelta};
use crate::error::Result;
use crate::router::Router;
use crate::tools::plan::build_plan;
use crate::tree::event::Event;
use async_stream::try_stream;
use futures::{Stream, StreamExt, stream};
use serde_json::Value;
use std::mem;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};
use wind_ai::{Chat, Chunk, Message, Model, ProviderError, Role};
use wind_rule::RuleSet;

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

enum LlmEvent {
    Block(Vec<BlockDelta>),
    Finish(Message),
}

fn rewrite_body(model: &Model, mut body: Value, rules: Option<&RuleSet>) -> Result<Value> {
    if let Some(rules) = rules {
        apply_rules(rules, &mut body, &context_of(model))?;
    }
    Ok(body)
}

pub struct LlmJob {
    adapter: Chat,
    model: Model,
    contexts: Vec<Message>,
    router: Arc<Router>,
    rules: Option<RuleSet>,
}
impl LlmJob {
    pub fn new(adapter: Chat, contexts: Vec<Message>, model: Model, router: Arc<Router>) -> Self {
        log::debug!(
            "[New LlmTask]\nmodel: {}\nadapter: {}\ncontexts: {}",
            model,
            adapter.as_ref(),
            Lines(&contexts)
        );

        Self {
            adapter,
            rules: rules_of(&model),
            model,
            contexts,
            router,
        }
    }

    fn run_inner(&self, ctx: TaskContext) -> impl Stream<Item = Result<LlmEvent>> + Send {
        let Self {
            adapter,
            model,
            contexts,
            router,
            rules,
        } = self;
        let streaming = model
            .config
            .as_ref()
            .and_then(|config| config.get("stream"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut absorber = BlockAbsorb::new(Role::Assistant);
        let mut pending = Vec::new();
        let mut flush = interval(FLUSH_INTERVAL);
        flush.set_missed_tick_behavior(MissedTickBehavior::Delay);

        try_stream! {
            if ctx.cancel.is_cancelled() {
                yield LlmEvent::Finish(absorber.finish().into());
                return
            }
            let tools = router.tools();
            log::debug!("[LlmTask] tools: {}", Lines(&tools));
            let prepared = adapter.body(
                model,
                contexts,
                (!tools.is_empty()).then_some(tools.as_slice()),
            )?;
            let body = rewrite_body(model, prepared, rules.as_ref())?;
            let mut chunks: Pin<
                Box<dyn Stream<Item = std::result::Result<Chunk, ProviderError>> + Send + '_>,
            > = if streaming {
                let chunks = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    chunks = adapter.once_stream(model, body) => chunks,
                };
                Box::pin(chunks?)
            } else {
                let message = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    message = adapter.once(model, body) => message,
                };
                Box::pin(stream::iter([Ok(Chunk::Full(message?)), Ok(Chunk::Done)]))
            };
            let outcome = loop {
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => break Ok(()),
                    chunk = chunks.next() => match chunk {
                        Some(Ok(Chunk::Delta(delta))) => {
                            pending.extend(absorber.absorb_delta(delta));
                        }
                        Some(Ok(Chunk::Full(message))) => {
                            if !pending.is_empty() {
                                yield LlmEvent::Block(mem::take(&mut pending));
                            }
                            yield LlmEvent::Finish(message);
                            return
                        },
                        Some(Ok(Chunk::Done)) | None => break Ok(()),
                        Some(Err(error)) => break Err(error),
                    },
                    _ = flush.tick(), if !pending.is_empty() => {
                        yield LlmEvent::Block(mem::take(&mut pending));
                    }
                }
            };
            if !pending.is_empty() {
                yield LlmEvent::Block(mem::take(&mut pending));
            }
            outcome?;
            yield LlmEvent::Finish(absorber.finish().into());
        }
    }
}

#[async_trait::async_trait]
impl Task for LlmJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let mut events = Box::pin(self.run_inner(ctx));
        while let Some(event) = events.next().await {
            match event {
                Ok(LlmEvent::Finish(result)) => {
                    let plan = build_plan(&self.router, &result);
                    let _ = event_tx
                        .send(Event::Completed {
                            node,
                            job,
                            result,
                            plan,
                        })
                        .await;
                    return;
                }
                Ok(LlmEvent::Block(delta)) => {
                    let _ = event_tx.send(Event::Partial { node, job, delta }).await;
                }
                Err(err) => {
                    log::error!("[jobs] llm run failed on node {node} job {job}: {err}");
                    let _ = event_tx
                        .send(Event::Failed {
                            node,
                            job: Some(job),
                            error: err.to_string(),
                        })
                        .await;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LlmJob, rewrite_body};
    use crate::jobs::rule::compile_rules;
    use crate::jobs::{Task, TaskContext};
    use crate::router::{Route, RouteSource, Router};
    use crate::tree::event::Event;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio::time::timeout;
    use wind_ai::{AdapterType, Chat, Content, Model, adapter_of};
    use wind_rule::RuleSet;

    fn model(rule_str: Option<&str>) -> Model {
        Model {
            rule_str: rule_str.map(str::to_string),
            ..Model::new(
                "deepseek-chat",
                AdapterType::OpenAICompletion,
                "http://localhost",
                "key",
            )
        }
    }

    #[test]
    fn the_rules_rewrite_the_request_body_before_it_is_sent() {
        let rules = compile_rules(r#"[{"type": "remove", "path": "reasoning_content"}]"#)
            .expect("compile the rules");
        let body = rewrite_body(
            &model(None),
            json!({"model": "deepseek-chat", "reasoning_content": "kept"}),
            Some(&rules),
        )
        .expect("rewrite the body");
        assert_eq!(body, json!({"model": "deepseek-chat"}));
    }

    #[test]
    fn a_model_without_usable_rules_sends_the_body_untouched() {
        let prepared = json!({"model": "deepseek-chat", "reasoning_content": "kept"});
        let none: Option<&RuleSet> = None;
        assert_eq!(
            rewrite_body(&model(None), prepared.clone(), none).expect("keep the body"),
            prepared
        );
    }

    #[test]
    fn a_job_compiles_the_rules_of_its_model_and_ignores_broken_ones() {
        let with_rules = LlmJob::new(
            chat(),
            Vec::new(),
            model(Some(r#"[{"type": "remove", "path": "x"}]"#)),
            Arc::new(Router::new("chat")),
        );
        assert!(with_rules.rules.is_some());
        let broken = LlmJob::new(
            chat(),
            Vec::new(),
            model(Some("not json")),
            Arc::new(Router::new("chat")),
        );
        assert!(broken.rules.is_none());
    }

    fn chat() -> Chat {
        adapter_of(AdapterType::OpenAICompletion)
            .into_chat()
            .expect("chat adapter")
    }

    #[tokio::test]
    async fn a_broken_stream_flushes_the_tool_block_but_never_schedules_it() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut model = model(None);
        model.base_url = format!("http://{}", listener.local_addr().unwrap());
        model.config = Some([("stream".into(), json!(true))].into_iter().collect());
        let mut router = Router::new("chat");
        router
            .replace(
                RouteSource::Host,
                vec![Route::capability("chat", "chat capability", model.clone())],
            )
            .unwrap();
        let job = Box::new(LlmJob::new(chat(), Vec::new(), model, Arc::new(router)));
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut method = [0; 4];
            socket.read_exact(&mut method).await.unwrap();
            assert_eq!(&method, b"POST");
            let call = json!({"index":0,"id":"call","type":"function","function":{
                "name":"chat", "arguments":r#"{"params":[{"kind":"text","content":"go"}]}"#
            }});
            let frame = json!({"id":"x","object":"chat.completion.chunk","created":1,"model":"chat","choices":[{"index":0,"delta":{"tool_calls":[call]}}]});
            let body = format!("data: {frame}\n\ndata: invalid-json\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket
        };
        let (send, mut events) = mpsc::channel(8);
        let ctx = TaskContext {
            node: 1,
            job: 2,
            cancel: Default::default(),
        };
        let ((), _socket) = timeout(Duration::from_secs(5), async {
            tokio::join!(job.run(ctx, send), server)
        })
        .await
        .unwrap();
        assert!(
            matches!(events.recv().await, Some(Event::Partial { delta, .. }) if delta.iter().any(|block| matches!(&block.content, Content::ToolCallReq { call_id, .. } if call_id == "call")))
        );
        assert!(matches!(
            events.recv().await,
            Some(Event::Failed { job: Some(2), .. })
        ));
        assert!(events.recv().await.is_none());
    }
}
