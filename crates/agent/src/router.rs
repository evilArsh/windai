mod catalog;
mod names;
pub use catalog::{Catalog, CatalogEntry, CatalogQuery};

use self::names::ToolNames;
use super::error::{CoreError, Result};
use super::jobs::{Job, model::ModelJob, toolcall::ToolCallJob};
use super::tree::{Plan, Spawn, SpawnTarget, Step};
use crate::context::Contexts;
use crate::rule::{context_of, rules_of};
use crate::tools::{self, MODEL_SOURCE, ToolArg, ToolId};
use ::tools::{Tool, ToolCapabilities, ToolHost};
use ai::{Content, Message, Model, Tools};
use rand::seq::IteratorRandom;
use rule::{EvalContext, RuleSet};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// A registered model and its rules compiled at registration
pub(crate) struct RegisteredModel {
    model: Model,
    rules: Option<Arc<RuleSet>>,
    context: Arc<EvalContext>,
}

impl RegisteredModel {
    pub(crate) fn model(&self) -> &Model {
        &self.model
    }

    pub(crate) fn rules(&self) -> Option<&RuleSet> {
        self.rules.as_deref()
    }

    pub(crate) fn context(&self) -> &EvalContext {
        &self.context
    }
}

#[derive(Default)]
pub(crate) struct RequestTools {
    pub declarations: Vec<Tools>,
    entries: HashMap<String, DeclaredTool>,
}

struct DeclaredTool {
    id: ToolId,
    capabilities: ToolCapabilities,
}

#[derive(Clone, Default)]
pub struct Router {
    models: BTreeMap<ToolId, Arc<RegisteredModel>>,
    tool_host: BTreeMap<String, Arc<dyn ToolHost>>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_defaults() -> Result<Self> {
        let mut router = Self::new();
        router.tool_hosts(tools::hosts())?;
        Ok(router)
    }

    pub fn tool_hosts(
        &mut self,
        hosts: impl IntoIterator<Item = Arc<dyn ToolHost>>,
    ) -> Result<&mut Self> {
        for host in hosts {
            self.tool_host(host)?;
        }
        Ok(self)
    }

    pub fn model(&mut self, mut model: Model) -> Result<&mut Self> {
        if model.adapter.is_llm() {
            model
                .config
                .get_or_insert_default()
                .entry("stream")
                .or_insert(Value::Bool(true));
        }
        let id = ToolId::model(&model.source, &model.name);
        if self.models.contains_key(&id) {
            return Err(CoreError::ToolNameConflict { name: model.name });
        }
        if id.declared_name().is_none() {
            return Err(CoreError::Denied(format!("invalid model address: {id:?}")));
        }
        let registered = RegisteredModel {
            rules: rules_of(&model)?.map(Arc::new),
            context: Arc::new(context_of(&model)),
            model,
        };
        self.models.insert(id, Arc::new(registered));
        Ok(self)
    }

    pub fn tool_host(&mut self, host: Arc<dyn ToolHost>) -> Result<&mut Self> {
        let source = host.source().to_owned();
        if source == MODEL_SOURCE || self.tool_host.contains_key(&source) {
            return Err(CoreError::ToolNameConflict { name: source });
        }
        self.tool_host.insert(source, host);
        Ok(self)
    }

    pub fn tools(&self) -> Vec<Tools> {
        self.prepare_tools().declarations
    }

    pub(crate) fn prepare_tools(&self) -> RequestTools {
        let mut request = RequestTools::default();
        let mut names = ToolNames::default();
        let mut declare = |id: ToolId, tool: Tool| {
            let Some(name) = names.encode(&id) else {
                return;
            };
            let declared = DeclaredTool {
                id,
                capabilities: tool.capabilities,
            };
            if request.entries.contains_key(&name) {
                log::warn!("duplicate tool declaration {name}, skipped");
                return;
            }
            request.entries.insert(name.clone(), declared);
            request.declarations.push(tools::declaration(name, &tool));
        };
        for (id, model) in &self.models {
            if model.model().api_key.is_empty() {
                continue;
            }
            declare(id.clone(), tools::tool_of(model.model()));
        }
        for (host_source, host) in &self.tool_host {
            let mut tools = host.list_tools();
            tools.sort_by(|left, right| {
                (&left.source, &left.server_name, &left.tool_name).cmp(&(
                    &right.source,
                    &right.server_name,
                    &right.tool_name,
                ))
            });
            for tool in tools {
                let id = ToolId::new(
                    host_source,
                    &tool.source,
                    &tool.server_name,
                    &tool.tool_name,
                );
                declare(id, tool);
            }
        }
        request
    }

    pub fn available(&self, tool: &str) -> bool {
        ToolId::from_full_name(tool)
            .and_then(|id| self.models.get(&id))
            .is_some_and(|model| !model.model().api_key.is_empty())
    }

    pub(crate) fn pick_model_tool(&self) -> Option<String> {
        let mut rng = rand::rng();
        let candidates = self
            .models
            .iter()
            .filter(|(_, model)| !model.model().api_key.is_empty());
        candidates
            .clone()
            .filter(|(_, model)| model.model().adapter.is_llm())
            .choose(&mut rng)
            .or_else(|| candidates.choose(&mut rng))
            .and_then(|(id, _)| id.declared_name())
    }

    pub(crate) fn host(&self, source: &str) -> Option<Arc<dyn ToolHost>> {
        self.tool_host.get(source).cloned()
    }

    pub(crate) fn build(
        self: &Arc<Self>,
        spawn: &mut Spawn,
        contexts: Arc<Contexts>,
    ) -> Result<Box<dyn Job>> {
        if !spawn.is_call() && contexts.last_message().is_none() {
            return Err(CoreError::Denied("input content is empty".into()));
        }
        let tool_name = spawn.tool();
        let id = ToolId::from_full_name(tool_name)
            .ok_or_else(|| CoreError::Denied(format!("invalid tool address: {tool_name}")))?;
        match &mut spawn.target {
            SpawnTarget::ModelRun { .. } => {
                let model = self
                    .models
                    .get(&id)
                    .ok_or_else(|| CoreError::Denied(format!("unknown model: {}", spawn.tool)))?;
                Ok(Box::new(ModelJob::new(
                    contexts,
                    Arc::clone(model),
                    Arc::clone(self),
                )))
            }
            SpawnTarget::ToolCall { call_id, params } => {
                let host = self
                    .host(&id.host_source)
                    .ok_or_else(|| CoreError::Denied(format!("unknown tool: {}", spawn.tool)))?;
                let params = params.take().ok_or_else(|| {
                    CoreError::Denied(format!("missing params for {}", spawn.tool))
                })?;
                Ok(Box::new(ToolCallJob::new(
                    call_id.clone(),
                    id,
                    params,
                    host,
                    spawn.options.fork.then_some(contexts),
                )))
            }
        }
    }
}

impl RequestTools {
    pub(crate) fn plan(&self, message: &Message) -> Plan {
        let mut plan = Plan::default();
        for content in &message.content {
            let Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
            } = content
            else {
                continue;
            };
            let step = self
                .decide(call_id, call_name, call_arguments.as_deref())
                .unwrap_or_else(|error| Step::Deny {
                    call_id: call_id.clone(),
                    reason: error.to_string(),
                });
            plan.steps.push(step);
        }
        plan
    }

    fn decide(&self, call_id: &str, tool: &str, arguments: Option<&str>) -> Result<Step> {
        if call_id.trim().is_empty() {
            return Err(CoreError::Denied("missing tool call ID".into()));
        }
        let declared = self
            .entries
            .get(tool)
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool}")))?;
        let arguments =
            arguments.ok_or_else(|| CoreError::Denied("missing tool arguments".into()))?;
        let arg = ToolArg::parse(arguments)
            .map_err(|error| CoreError::Denied(format!("invalid tool arguments: {error}")))?;
        arg.options.validate(declared.capabilities)?;
        let address = declared
            .id
            .declared_name()
            .ok_or_else(|| CoreError::Denied(format!("invalid tool address: {tool}")))?;
        let target = if declared.id.host_source == MODEL_SOURCE {
            SpawnTarget::ModelRun {
                call_id: Some(call_id.to_owned()),
                input: content_input(arg.params)?,
            }
        } else {
            SpawnTarget::ToolCall {
                call_id: call_id.to_owned(),
                params: Some(arg.params),
            }
        };
        Ok(Step::Spawn(Spawn {
            tool: address,
            options: arg.options,
            target,
        }))
    }
}

fn content_input(params: Value) -> Result<Vec<Content>> {
    let contents: Vec<Content> = serde_json::from_value(params)
        .map_err(|error| CoreError::Denied(format!("invalid tool params: {error}")))?;
    if contents.is_empty() {
        return Err(CoreError::Denied("tool params cannot be empty".into()));
    }
    let mut input = Vec::new();
    let mut texts = Vec::new();
    let mut text_index = None;
    for content in contents {
        match content {
            Content::Audio { .. } | Content::File { .. } | Content::Image { .. } => {
                input.push(content)
            }
            other => {
                text_index.get_or_insert(input.len());
                texts.push(other.to_string());
            }
        }
    }
    if let Some(index) = text_index {
        input.insert(index, Content::new_text(texts.join("\n\n")));
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::{
        CatalogQuery, Contexts, CoreError, Router, SpawnTarget, Step, Tool, ToolCapabilities,
        ToolHost, ToolId,
    };
    use crate::context::{Context, Kind, TurnId};
    use crate::handler::Command;
    use crate::jobs::TaskContext;
    use crate::tree::event::Event;
    use ::tools::{CallCtx, ToolChunk, ToolDelta, ToolRequest, ToolStream};
    use ai::{AdapterType, Content, Message, Model, Role, Tools};
    use async_stream::try_stream;
    use schemars::schema_for;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio::time::Instant;
    use tokio_util::sync::CancellationToken;

    fn model(name: &str, adapter: AdapterType) -> Model {
        Model::new("demo", "test_host", name, "", adapter, "", "test")
    }

    struct Host {
        source: &'static str,
        tools: Mutex<Vec<Tool>>,
    }

    impl Host {
        fn new(source: &'static str) -> Self {
            Self {
                source,
                tools: Mutex::new(vec![Tool {
                    source: "demo".into(),
                    server_name: "echoes".into(),
                    tool_name: "echo".into(),
                    description: String::new(),
                    input: Some(schema_for!(String)),
                    capabilities: ToolCapabilities::NONE,
                }]),
            }
        }
    }

    impl ToolHost for Host {
        fn source(&self) -> &str {
            self.source
        }

        fn list_tools(&self) -> Vec<Tool> {
            self.tools.lock().unwrap().clone()
        }

        fn timeout(&self, request: &ToolRequest) -> Duration {
            if request.arguments == "burst" {
                Duration::from_millis(25)
            } else {
                Duration::from_secs(10)
            }
        }

        fn call(&self, request: ToolRequest, ctx: CallCtx) -> ToolStream<'_> {
            Box::pin(try_stream! {
                assert_eq!((ctx.call_id.as_str(), ctx.node), ("c", 2));
                let remaining = ctx.deadline.saturating_duration_since(Instant::now());
                assert!(remaining > Duration::ZERO && remaining <= Duration::from_secs(10));
                if request.arguments == "history" {
                    yield ToolChunk::Finish(json!(ctx.extensions.get::<Contexts>().map(|contexts| contexts.messages())));
                    return;
                }
                if request.arguments == "burst" {
                    yield ToolChunk::Delta(ToolDelta::Text {text:"你".repeat(25000)});
                }
                if request.arguments != "empty" {
                    yield ToolChunk::Finish(json!([
                        self.source, request.source, request.server_name,
                        request.tool_name, request.arguments, ctx.cancel.is_cancelled()
                    ]));
                }
            })
        }
    }

    #[test]
    fn selection_uses_available_models_and_prefers_llms() {
        let mut router = Router::new();
        for name in ["!invalid", "a_d_b", "a_m_b"] {
            assert!(
                router
                    .model(model(name, AdapterType::OpenAICompletion))
                    .is_err()
            );
        }
        let mut empty = model("empty", AdapterType::OpenAICompletion);
        empty.api_key.clear();
        router.model(empty).expect("register disabled model");
        assert_eq!(router.pick_model_tool(), None);
        router
            .model(model("ocr", AdapterType::DeepSeekOcr))
            .expect("register fallback");
        assert_eq!(
            router.pick_model_tool().as_deref(),
            Some("agent_m_demo_m_model_m_ocr")
        );
        for name in ["z-chat", "b-chat"] {
            router
                .model(model(name, AdapterType::OpenAIResponses))
                .expect("register chat");
        }
        assert!(matches!(
            router.pick_model_tool().as_deref(),
            Some("agent_m_demo_m_model_m_z-chat" | "agent_m_demo_m_model_m_b-chat")
        ));
    }

    #[test]
    fn a_dotted_model_name_is_declared_and_resolved_through_its_escape() {
        let mut router = Router::new();
        let declared = "agent_m_demo_m_model_m_gpt-6_d_2-sol";
        router
            .model(model("gpt-6.2-sol", AdapterType::OpenAICompletion))
            .unwrap();
        assert_eq!(router.pick_model_tool().as_deref(), Some(declared));

        let request = router.prepare_tools();
        let arguments = json!({ "params": [Content::new_text("hello")] });
        let Step::Spawn(spawn) = request
            .decide("c", declared, Some(&arguments.to_string()))
            .expect("resolve the escaped model name")
        else {
            panic!("expected a spawn step");
        };
        assert_eq!(spawn.tool(), declared);
    }

    #[test]
    fn registration_rejects_duplicate_model_names_and_host_sources() {
        let mut router = Router::new();
        router
            .model(model("chat", AdapterType::OpenAICompletion))
            .unwrap();
        assert!(
            matches!(router.model(model("chat", AdapterType::DeepSeekOcr)),
            Err(CoreError::ToolNameConflict { name }) if name == "chat")
        );

        router.tool_host(Arc::new(Host::new("files"))).unwrap();
        for source in ["files", "agent"] {
            assert!(matches!(router.tool_host(Arc::new(Host::new(source))),
                Err(CoreError::ToolNameConflict { name }) if name == source));
        }
        assert!(router.host("agent").is_none());
    }

    fn task_context() -> TaskContext {
        TaskContext {
            config: None,
            node: 2,
            job: 1,
            cancel: CancellationToken::new(),
            extensions: Default::default(),
        }
    }

    #[tokio::test]
    async fn jobs_for_the_same_local_tool_name_call_the_requested_host() {
        let mut router = Router::new();
        let hosts: Vec<Arc<dyn ToolHost>> =
            vec![Arc::new(Host::new("files")), Arc::new(Host::new("notes"))];
        router.tool_hosts(hosts).expect("register both hosts");
        let router = Arc::new(router);
        for source in ["notes", "files"] {
            let name = format!("{source}_m_demo_m_echoes_m_echo");
            let ctx = task_context();
            let Step::Spawn(mut spawn) = router
                .prepare_tools()
                .decide("c", &name, Some(r#"{"params":"hello"}"#))
                .unwrap()
            else {
                panic!("expected tool call");
            };
            let job = router
                .build(&mut spawn, Arc::new(Contexts::default()))
                .unwrap();
            let (tx, mut rx) = mpsc::channel(4);
            job.run(ctx, tx).await;
            let Command::Event(Event::Completed { result, .. }) = rx.try_recv().unwrap() else {
                panic!("expected a result for {name}");
            };
            let expected = json!([source, "demo", "echoes", "echo", "hello", false]);
            assert_eq!(
                result.message_data().unwrap(),
                &Message::new(Role::Tool, vec![Content::new_tool_result("c", expected)])
            );
        }
    }

    #[tokio::test]
    async fn hashed_calls_dispatch_to_the_correct_mod_and_forward_the_task_context() {
        let host = Host::new("mcp");
        let descriptor = host.tools.lock().unwrap().pop().unwrap();
        let mut tools = Vec::new();
        let mut expected = Vec::new();
        for suffix in ["a", "b"] {
            let source = format!("{}{suffix}", "s".repeat(46));
            let mut tool = descriptor.clone();
            tool.source = source.clone();
            tool.server_name = "fetch".into();
            tool.tool_name = "read".into();
            tools.push(tool);
            expected.push(source);
        }
        let mut invalid = tools[0].clone();
        invalid.tool_name = "ambiguous_m_name".into();
        tools.push(invalid);
        let mut router = Router::new();
        *host.tools.lock().unwrap() = tools;
        router.tool_host(Arc::new(host)).unwrap();
        let router = Arc::new(router);
        let calls: Vec<_> = {
            let request = router.prepare_tools();
            assert_eq!(request.declarations.len(), 2);
            request
                .declarations
                .iter()
                .map(|declaration| {
                    let Tools::Function(function) = declaration;
                    let Step::Spawn(spawn) = request
                        .decide("c", &function.name, Some(r#"{"params":"hello"}"#))
                        .unwrap()
                    else {
                        panic!("expected tool call");
                    };
                    spawn
                })
                .collect()
        };
        for (mut spawn, source) in calls.into_iter().zip(expected) {
            let name = spawn.tool().to_owned();
            let task = task_context();
            let job = router
                .build(&mut spawn, Arc::new(Contexts::default()))
                .unwrap();
            task.cancel.cancel();
            let (tx, mut rx) = mpsc::channel(1);
            job.run(task, tx).await;
            let Command::Event(Event::Completed { result, .. }) = rx.recv().await.unwrap() else {
                panic!("expected result for {name}");
            };
            assert_eq!(
                result.message_data().unwrap().content,
                [Content::new_tool_result(
                    "c",
                    json!(["mcp", source, "fetch", "read", "hello", true])
                )]
            );
        }
    }

    #[test]
    fn declaration_order_and_aliases_are_independent_of_host_enumeration() {
        let host = Arc::new(Host::new("mcp"));
        let mut router = Router::new();
        router.tool_host(host.clone()).unwrap();
        let mut tools = host.tools.lock().unwrap();
        let mut second = tools[0].clone();
        second.source = "very-long-source".repeat(4);
        second.tool_name = "lookup".into();
        tools.push(second);
        drop(tools);
        let declarations = serde_json::to_value(router.tools()).unwrap();
        host.tools.lock().unwrap().reverse();
        assert_eq!(declarations, serde_json::to_value(router.tools()).unwrap());
        let catalog = router.catalog(&CatalogQuery {
            host_source: Some("mcp".into()),
            tool_name: Some("lookup".into()),
            include_schema: true,
            ..Default::default()
        });
        assert_eq!(catalog.hosts, ["mcp"]);
        assert_eq!(catalog.tools.len(), 1);
        assert_eq!(catalog.tools[0].id.tool_name, "lookup");
        assert_eq!(
            catalog.tools[0].parameters.as_ref().unwrap()["properties"]["params"]["type"],
            "string"
        );
    }

    #[test]
    fn overlapping_model_requests_resolve_only_the_tools_each_request_offered() {
        let host = Arc::new(Host::new("mcp"));
        host.tools.lock().unwrap()[0].source = "s".repeat(55);
        let mut router = Router::new();
        router.tool_host(host.clone()).unwrap();
        let first = router.prepare_tools();
        host.tools.lock().unwrap()[0].tool_name = "next".into();
        let second = router.prepare_tools();
        let Tools::Function(old) = &first.declarations[0];
        let Tools::Function(new) = &second.declarations[0];
        let args = Some(r#"{"params":"hello"}"#);
        assert!(second.decide("c", &old.name, args).is_err());
        assert!(first.decide("c", &new.name, args).is_err());
        assert!(second.decide("c", &new.name, args).is_ok());
        let Step::Spawn(spawn) = first.decide("c", &old.name, args).unwrap() else {
            panic!("expected the first request's tool");
        };
        assert_eq!(
            spawn.tool(),
            ToolId::new("mcp", &"s".repeat(55), "echoes", "echo")
                .declared_name()
                .unwrap()
        );
    }

    #[test]
    fn registered_rules_read_their_models_context_and_invalid_rules_block_registration() {
        let mut router = Router::new();
        for name in ["chat", "summary"] {
            let mut model = model(name, AdapterType::OpenAICompletion);
            model.rule_str =
                Some(r#"[{"kind":"compute","path":"model","expr":"$ctx.name"}]"#.into());
            router.model(model).unwrap();
        }
        let mut invalid = model("baseline", AdapterType::OpenAICompletion);
        invalid.rule_str = Some(r#"[{"kind":"unknown_operation"}]"#.into());
        assert!(
            matches!(router.model(invalid), Err(CoreError::Denied(error)) if error.contains("demo/baseline"))
        );

        for name in ["summary", "chat"] {
            let registered = &router.models[&ToolId::new("agent", "demo", "model", name)];
            let mut body = json!({"model": "initial"});
            registered
                .rules()
                .unwrap()
                .apply(&mut body, registered.context())
                .unwrap();
            assert_eq!(body["model"], json!(name));
        }
        assert!(!router.available("agent_m_demo_m_model_m_baseline"));
    }

    #[test]
    fn plan_preserves_call_order_and_normalizes_multimodal_model_input() {
        let mut router = Router::new();
        router
            .model(model("chat", AdapterType::OpenAICompletion))
            .unwrap();
        let tool = "agent_m_demo_m_model_m_chat";
        let image = Content::new_image("aW1n");
        let audio = Content::new_audio("YXVk", "wav");
        let file = Content::new_file("ZG9j", None);
        let arguments = json!({
            "params": [image, Content::new_text("first"), audio, Content::new_text("second"), file],
            "options": {"mode": "background", "fork": true}
        });
        let plan = router.prepare_tools().plan(&Message::new(
            Role::Assistant,
            vec![
                Content::new_tool_req("unknown", "missing_m_tool", Some(r#"{"params":{}}"#)),
                Content::new_text("delegate"),
                Content::new_tool_req("child", tool, Some(arguments.to_string())),
                Content::new_tool_req("empty", tool, Some(r#"{"params":[]}"#)),
            ],
        ));

        let [
            Step::Deny {
                call_id: unknown, ..
            },
            Step::Spawn(run),
            Step::Deny { call_id: empty, .. },
        ] = plan.steps.as_slice()
        else {
            panic!("unexpected plan: {:?}", plan.steps);
        };
        assert_eq!(unknown, "unknown");
        assert_eq!(empty, "empty");
        let SpawnTarget::ModelRun { input, .. } = &run.target else {
            panic!("expected model")
        };
        assert_eq!(run.call_id(), Some("child"));
        assert_eq!(run.tool, tool);
        assert!(run.is_detached() && run.options.fork);
        assert_eq!(
            json!(input),
            json!([image, Content::new_text("first\n\nsecond"), audio, file])
        );
    }

    #[tokio::test]
    async fn only_forked_calls_receive_the_inherited_snapshot() {
        let host = Arc::new(Host::new("local"));
        host.tools.lock().unwrap()[0].capabilities = ToolCapabilities::MODEL;
        let mut router = Router::new();
        router.tool_host(host).expect("register host");
        let router = Arc::new(router);
        let mut contexts = Contexts::default();
        let message = Message::new(Role::User, vec![Content::new_text("earlier")]);
        contexts.push(Context::new(
            1,
            TurnId::generate(),
            Kind::message(message.clone()),
        ));
        for (fork, snapshot, expected) in [
            (true, contexts.clone(), json!([message])),
            (true, Contexts::default(), json!([])),
            (false, contexts, Value::Null),
        ] {
            let args = json!({"params":"history","options":{"fork":fork}});
            let Step::Spawn(mut spawn) = router
                .prepare_tools()
                .decide("c", "local_m_demo_m_echoes_m_echo", Some(&args.to_string()))
                .expect("plan")
            else {
                panic!("expected call")
            };
            let job = router.build(&mut spawn, Arc::new(snapshot)).expect("build");
            let (tx, mut rx) = mpsc::channel(4);
            job.run(task_context(), tx).await;
            let Some(Command::Event(Event::Completed { result, .. })) = rx.recv().await else {
                panic!("result")
            };
            assert_eq!(
                result.message_data().unwrap(),
                &Message::new(Role::Tool, vec![Content::new_tool_result("c", expected)])
            );
        }
    }

    #[test]
    fn external_calls_use_declared_options_and_require_valid_arguments() {
        let host = Arc::new(Host::new("local"));
        let mut router = Router::new();
        router.tool_host(host.clone()).unwrap();
        let tool = "local_m_demo_m_echoes_m_echo";
        let args = r#"{"params":"hello"}"#;
        let before = router.prepare_tools();
        for (id, invalid) in [
            (" ", Some(args)),
            ("c", None),
            ("c", Some("{")),
            ("c", Some("{}")),
            ("c", Some(r#"["hello",{}]"#)),
            ("c", Some(r#"{"params":"hello","options":[]}"#)),
            ("c", Some(r#"{"params":"hello","extra":1}"#)),
            ("c", Some(r#"{"params":"hello","fork":false}"#)),
            (
                "c",
                Some(r#"{"params":"hello","options":{"unknown":true}}"#),
            ),
            ("c", Some(r#"{"params":"hello","options":{"fork":null}}"#)),
            (
                "c",
                Some(r#"{"params":"hello","options":{"mode":"invalid"}}"#),
            ),
            (
                "c",
                Some(r#"{"params":"hello","options":{"mode":"background"}}"#),
            ),
            ("c", Some(r#"{"params":"hello","options":{"fork":true}}"#)),
            (
                "c",
                Some(r#"{"params":"hello","options":{"approval":true}}"#),
            ),
        ] {
            assert!(
                matches!(before.decide(id, tool, invalid), Err(CoreError::Denied(_))),
                "{id:?} {invalid:?}"
            );
        }
        for options in [
            json!({}),
            json!({"mode":"sync","approval":false,"fork":false}),
        ] {
            let arguments = json!({"params":"hello","options":options}).to_string();
            before
                .decide("c", tool, Some(&arguments))
                .expect("explicit defaults");
        }
        {
            let mut tools = host.tools.lock().unwrap();
            let declaration = &mut tools[0];
            declaration.capabilities = ToolCapabilities::MODEL;
        }
        let after = router.prepare_tools();
        assert!(
            before
                .decide(
                    "c",
                    tool,
                    Some(r#"{"params":"hello","options":{"approval":true}}"#)
                )
                .is_err()
        );
        for (arguments, flags) in [
            (args, (false, false, false)),
            (
                r#"{"params":"hello","options":{"fork":true}}"#,
                (true, false, false),
            ),
            (
                r#"{"params":"hello","options":{"mode":"background"}}"#,
                (false, true, false),
            ),
            (
                r#"{"params":"hello","options":{"approval":true}}"#,
                (false, false, true),
            ),
        ] {
            let Step::Spawn(call) = after.decide("c", tool, Some(arguments)).unwrap() else {
                panic!("expected an external tool call for {arguments}");
            };
            assert_eq!(
                (call.options.fork, call.is_detached(), call.options.approval),
                flags,
                "{arguments}"
            );
            assert_eq!(call.tool, tool);
            assert_eq!(call.call_id(), Some("c"));
            assert!(
                matches!(call.target,SpawnTarget::ToolCall{params:Some(ref v),..} if v == "hello")
            );
        }
    }

    #[test]
    fn a_stored_request_cannot_supply_missing_tool_job_params() {
        let mut router = Router::new();
        router.tool_host(Arc::new(Host::new("local"))).unwrap();
        let router = Arc::new(router);
        let user = Context::new(
            1,
            TurnId::generate(),
            Kind::message(Message::new(
                Role::User,
                vec![Content::new_text("echo hello")],
            )),
        );
        let call = Content::new_tool_req(
            "c",
            "local_m_demo_m_echoes_m_echo",
            Some(r#"{"params":"hello"}"#),
        );
        let message = Message::new(Role::Assistant, vec![call]);
        let plan = router.prepare_tools().plan(&message);
        let [Step::Spawn(spawn)] = plan.steps.as_slice() else {
            panic!("expected tool call");
        };
        let request = Context::new(1, user.turn_id.clone(), Kind::message(message));
        let mut contexts = Contexts::default();
        assert!(contexts.push(user));
        assert!(contexts.push(request));
        let mut spawn = spawn.clone();
        router
            .build(&mut spawn, Arc::new(Contexts::default()))
            .expect("consume params");
        assert!(matches!(
            router.build(&mut spawn, Arc::new(contexts)),
            Err(CoreError::Denied(reason)) if reason.contains("missing params")
        ));
    }

    #[tokio::test]
    async fn full_batches_flush_before_the_tool_deadline() {
        let mut router = Router::new();
        router
            .tool_host(Arc::new(Host::new("local")))
            .expect("register");
        let router = Arc::new(router);
        let Step::Spawn(mut spawn) = router
            .prepare_tools()
            .decide(
                "c",
                "local_m_demo_m_echoes_m_echo",
                Some(r#"{"params":"burst"}"#),
            )
            .expect("call")
        else {
            panic!("expected call")
        };
        let job = router
            .build(&mut spawn, Arc::new(Contexts::default()))
            .expect("build");
        let (tx, mut rx) = mpsc::channel(4);
        job.run(task_context(), tx).await;
        let mut text = String::new();
        loop {
            match rx.recv().await {
                Some(Command::Event(Event::ToolDelta { delta, .. })) => {
                    for part in delta {
                        let ToolDelta::Text { text: part } = part else {
                            panic!("expected text")
                        };
                        assert!(part.len() <= 64 * 1024);
                        text.push_str(&part);
                    }
                }
                Some(Command::Event(Event::Completed { .. })) => break,
                _ => panic!("expected completed call"),
            }
        }
        assert_eq!(text, "你".repeat(25000));
    }

    #[tokio::test]
    async fn execution_uses_the_schema_available_after_dispatch() {
        let host = Arc::new(Host::new("local"));
        let mut router = Router::new();
        router.tool_host(host.clone()).unwrap();
        let router = Arc::new(router);
        let request = Content::new_tool_req(
            "c",
            "local_m_demo_m_echoes_m_echo",
            Some(r#"{"params":"hello"}"#),
        );
        let plan = router
            .prepare_tools()
            .plan(&Message::new(Role::Assistant, vec![request]));
        let [Step::Spawn(call)] = plan.steps.as_slice() else {
            panic!("unexpected plan: {:?}", plan.steps);
        };
        let build = |params: &Value| {
            let mut input = call.clone();
            let SpawnTarget::ToolCall { params: stored, .. } = &mut input.target else {
                panic!("tool")
            };
            *stored = Some(params.clone());
            router
                .build(&mut input, Arc::new(Contexts::default()))
                .unwrap()
        };
        let (empty_tx, mut empty_rx) = mpsc::channel(1);
        build(&json!("empty")).run(task_context(), empty_tx).await;
        assert!(
            matches!(empty_rx.recv().await, Some(Command::Event(Event::Failed { error, .. })) if error.contains("without a result"))
        );
        let SpawnTarget::ToolCall {
            params: Some(params),
            ..
        } = &call.target
        else {
            panic!("params")
        };
        let rejected = build(params);
        let malformed = build(&json!(42));
        let accepted = build(&json!(42));
        let removed = build(&json!(42));
        host.tools.lock().unwrap()[0].input = Some(schema_for!(u32));
        let (tx, mut rx) = mpsc::channel(4);
        rejected.run(task_context(), tx.clone()).await;
        host.tools.lock().unwrap()[0].input =
            Some(json!({"type":"invalid"}).try_into().expect("schema object"));
        malformed.run(task_context(), tx.clone()).await;
        host.tools.lock().unwrap()[0].input = Some(schema_for!(u32));
        accepted.run(task_context(), tx.clone()).await;
        host.tools.lock().unwrap().clear();
        removed.run(task_context(), tx).await;
        assert!(
            matches!(rx.recv().await, Some(Command::Event(Event::Failed { error, .. })) if error.contains("invalid tool params"))
        );
        assert!(
            matches!(rx.recv().await, Some(Command::Event(Event::Failed { error, .. })) if error.contains("invalid tool schema"))
        );
        assert!(matches!(
            rx.recv().await,
            Some(Command::Event(Event::Completed { .. }))
        ));
        assert!(
            matches!(rx.recv().await, Some(Command::Event(Event::Failed { error, .. })) if error.contains("unknown tool"))
        );
    }
}
