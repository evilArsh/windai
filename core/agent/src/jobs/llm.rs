use super::{Lines, Task, TaskContext};
use crate::block::{BlockAbsorb, BlockDelta};
use crate::error::Result;
use crate::rule::{apply_rules, context_of, rules_of};
use crate::tool::McpCaller;
use crate::tree::event::Event;
use async_stream::try_stream;
use futures::{Stream, StreamExt, stream};
use serde_json::Value;
use std::mem;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, sleep};
use wind_ai::{Chat, Chunk, Content, Message, Model, ProviderError, Role, Tools};
use wind_rule::RuleSet;

const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// MCP 工具列表的最长等待时间
const MCP_LIST_TIMEOUT: Duration = Duration::from_secs(10);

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

/// 工具结果进 tool 消息, 其余进 user 消息
pub(crate) fn messages_of(input: Vec<Content>) -> Vec<Message> {
    let mut results = Vec::new();
    let mut rest = Vec::new();
    for content in input {
        match content {
            Content::ToolCallRes { .. } => results.push(content),
            content => rest.push(content),
        }
    }
    let mut messages = Vec::new();
    if !results.is_empty() {
        messages.push(Message::new(Role::Tool, results));
    }
    if !rest.is_empty() {
        messages.push(Message::new(Role::User, rest));
    }
    messages
}

pub struct LlmJob {
    adapter: Chat,
    model: Model,
    contexts: Vec<Message>,
    tools: Vec<Tools>,
    mcp_caller: Option<Arc<dyn McpCaller>>,
    rules: Option<RuleSet>,
}
impl LlmJob {
    pub fn new(
        adapter: Chat,
        contexts: Vec<Message>,
        model: Model,
        tools: Vec<Tools>,
        mcp_caller: Option<Arc<dyn McpCaller>>,
    ) -> Self {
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
            tools,
            mcp_caller,
        }
    }

    fn run_inner(self, ctx: TaskContext) -> impl Stream<Item = Result<LlmEvent>> + Send {
        let Self {
            adapter,
            model,
            contexts,
            mut tools,
            mcp_caller,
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
            let specs = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => {
                    yield LlmEvent::Finish(absorber.finish().into());
                    return
                }
                specs = async {
                    match &mcp_caller {
                        Some(caller) => caller.list_tools().await,
                        None => Vec::new(),
                    }
                } => specs,
                () = sleep(MCP_LIST_TIMEOUT) => {
                    log::warn!(
                        "[LlmTask] wait for mcp tools timed out after {MCP_LIST_TIMEOUT:?}"
                    );
                    Vec::new()
                },
            };
            tools.extend(specs.into_iter().map(|spec| spec.declaration()));
            log::debug!("[LlmTask] tools: {}", Lines(&tools));
            let prepared = adapter.body(
                &model,
                &contexts,
                (!tools.is_empty()).then_some(tools.as_slice()),
            )?;
            let body = rewrite_body(&model, prepared, rules.as_ref())?;
            let mut chunks: Pin<
                Box<dyn Stream<Item = std::result::Result<Chunk, ProviderError>> + Send + '_>,
            > = if streaming {
                let chunks = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    chunks = adapter.once_stream(&model, body) => chunks,
                };
                Box::pin(chunks?)
            } else {
                let message = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        yield LlmEvent::Finish(absorber.finish().into());
                        return
                    },
                    message = adapter.once(&model, body) => message,
                };
                Box::pin(stream::iter([Ok(Chunk::Full(message?)), Ok(Chunk::Done)]))
            };
            loop {
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => break,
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
                        Some(Ok(Chunk::Done)) | None => break,
                        Some(Err(error)) => {
                            if !pending.is_empty() {
                                yield LlmEvent::Block(mem::take(&mut pending));
                            }
                            let mut message = absorber.finish();
                            message.push_content(Content::new_text(error.to_string()));
                            yield LlmEvent::Finish(message.into());
                            return
                        }
                    },
                    _ = flush.tick(), if !pending.is_empty() => {
                        yield LlmEvent::Block(mem::take(&mut pending));
                    }
                }
            }
            if !pending.is_empty() {
                yield LlmEvent::Block(mem::take(&mut pending));
            }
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
        let mut result = None;
        let mut error = None;
        while let Some(event) = events.next().await {
            match event {
                Ok(LlmEvent::Finish(message)) => {
                    result = Some(message);
                    break;
                }
                Ok(LlmEvent::Block(delta)) => {
                    let _ = event_tx.send(Event::Partial { node, job, delta }).await;
                }
                Err(err) => {
                    log::error!("[jobs] llm run failed on node {node} job {job}: {err}");
                    error = Some(err.to_string());
                    break;
                }
            }
        }

        if let Some(error) = error {
            let _ = event_tx
                .send(Event::Failed {
                    node,
                    job: Some(job),
                    error,
                })
                .await;
            return;
        };
        if let Some(result) = result {
            let _ = event_tx.send(Event::Completed { node, job, result }).await;
        };
    }
}

#[cfg(test)]
mod tests {
    use super::{LlmJob, rewrite_body};
    use crate::rule::compile_rules;
    use serde_json::json;
    use wind_ai::{AdapterType, Chat, Model, adapter_of};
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
            Vec::new(),
            None,
        );
        assert!(with_rules.rules.is_some());
        let broken = LlmJob::new(
            chat(),
            Vec::new(),
            model(Some("not json")),
            Vec::new(),
            None,
        );
        assert!(broken.rules.is_none());
    }

    fn chat() -> Chat {
        adapter_of(AdapterType::OpenAICompletion)
            .into_chat()
            .expect("chat adapter")
    }
}
