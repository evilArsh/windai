use super::error::{CoreError, Result};
use super::jobs::{Job, model::ModelJob, toolcall::ToolCallJob};
use super::tree::{ModelRun, Plan, Spawn, Step, ToolCall};
use crate::context::{Context, Contexts};
use crate::rule::{context_of, rules_of};
use crate::tools::{self, MODEL_SOURCE, ModelTool, Tool, ToolArg, ToolHost, ToolId};
use ai::{Content, Message, Model, Tools};
use jsonschema::Validator;
use rule::{EvalContext, RuleSet};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// A registered model and its rules compiled at registration
pub(crate) struct RegisteredModel {
    tool: ModelTool,
    rules: Option<Arc<RuleSet>>,
    context: Arc<EvalContext>,
}

impl RegisteredModel {
    pub(crate) fn tool(&self) -> &ModelTool {
        &self.tool
    }

    pub(crate) fn model(&self) -> &Model {
        &self.tool.model
    }

    pub(crate) fn rules(&self) -> Option<&RuleSet> {
        self.rules.as_deref()
    }

    pub(crate) fn context(&self) -> &EvalContext {
        &self.context
    }
}

struct CompiledValidator {
    schema: Value,
    validator: Arc<Validator>,
}

type Validators = Arc<Mutex<HashMap<String, CompiledValidator>>>;

#[derive(Clone, Default)]
pub struct Router {
    models: BTreeMap<String, Arc<RegisteredModel>>,
    tool_host: BTreeMap<String, Arc<dyn ToolHost>>,
    validators: Validators,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn model(&mut self, model: ModelTool) -> Result<&mut Self> {
        let name = model.name.clone();
        if self.models.contains_key(&name) {
            return Err(CoreError::ToolNameConflict { name });
        }
        let registered = RegisteredModel {
            rules: rules_of(&model.model).map(Arc::new),
            context: Arc::new(context_of(&model.model)),
            tool: model,
        };
        self.models.insert(name, Arc::new(registered));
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
        let models: Vec<Tool> = self
            .models
            .values()
            .map(|registered| registered.tool().as_tool())
            .collect();
        tools::declaration(MODEL_SOURCE, &models)
            .into_iter()
            .chain(self.tool_host.values().flat_map(|host| {
                let tools = host.list_tools();
                tools::declaration(host.source(), &tools)
            }))
            .collect()
    }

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
        let id = ToolId::from_name(tool)
            .filter(ToolId::is_valid)
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool}")))?;
        let declared = self
            .tool_of(&id)
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool}")))?;
        let arguments =
            arguments.ok_or_else(|| CoreError::Denied("missing tool arguments".into()))?;
        let arg: ToolArg = serde_json::from_str(arguments)
            .map_err(|error| CoreError::Denied(format!("invalid tool arguments: {error}")))?;
        if arg.mode.is_some() && !declared.mode {
            return Err(CoreError::Denied(format!("{tool} does not accept mode")));
        }
        if arg.fork.is_some() && !declared.fork {
            return Err(CoreError::Denied(format!("{tool} does not accept fork")));
        }
        let suspended = arg.approval.unwrap_or_default();
        if suspended && !declared.approval {
            return Err(CoreError::Denied(format!(
                "{tool} does not accept approval"
            )));
        }
        let fork = arg.fork.unwrap_or_default();
        let detached = arg.mode.unwrap_or_default().is_background();
        let spawn = if id.source() == MODEL_SOURCE {
            Spawn::ModelRun(ModelRun {
                tool: tool.to_owned(),
                call_id: Some(call_id.to_owned()),
                input: content_input(arg.params)?,
                fork,
                detached,
            })
        } else {
            self.validate_params(&id, &declared, &arg.params)?;
            Spawn::ToolCall(ToolCall {
                tool: tool.to_owned(),
                call_id: call_id.to_owned(),
                call_params: Some(arg.params),
                fork,
                detached,
                suspended,
            })
        };
        Ok(Step::Spawn(spawn))
    }

    fn tool_of(&self, id: &ToolId) -> Option<Tool> {
        if id.source() == MODEL_SOURCE {
            self.models
                .get(id.name())
                .map(|registered| registered.tool().as_tool())
        } else {
            self.host(id.source())?
                .list_tools()
                .into_iter()
                .find(|tool| tool.name == id.name())
        }
    }

    /// Cached per declared schema, recompiled when the content changes
    fn validator(&self, name: &str, schema: &Value) -> Result<Arc<Validator>> {
        let cached = {
            let validators = self
                .validators
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            validators
                .get(name)
                .filter(|compiled| compiled.schema == *schema)
                .map(|compiled| Arc::clone(&compiled.validator))
        };
        if let Some(validator) = cached {
            return Ok(validator);
        }
        let validator = Arc::new(jsonschema::validator_for(schema).map_err(|error| {
            CoreError::Denied(format!("invalid tool schema for {name}: {error}"))
        })?);
        self.validators
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                name.to_owned(),
                CompiledValidator {
                    schema: schema.clone(),
                    validator: Arc::clone(&validator),
                },
            );
        Ok(validator)
    }

    fn validate_params(&self, id: &ToolId, tool: &Tool, params: &Value) -> Result<()> {
        let Some(schema) = tool.input.as_ref() else {
            return Ok(());
        };
        let name = id.unique_name()?;
        self.validator(&name, schema.as_value())?
            .validate(params)
            .map_err(|error| CoreError::Denied(format!("invalid tool params: {error}")))
    }

    /// pick a default LLM model as tool,
    /// otherwise another no-LLM model, or None if no model
    pub(crate) fn pick_model_tool(&self) -> Option<String> {
        let mut fallback = None;
        for registered in self.models.values() {
            let id = ToolId::new(&registered.tool().name, MODEL_SOURCE);
            let name = match id.unique_name() {
                Ok(name) => name,
                Err(error) => {
                    log::warn!("{error}, model skipped");
                    continue;
                }
            };
            if registered.model().adapter.is_llm() {
                return Some(name);
            }
            fallback.get_or_insert(name);
        }
        fallback
    }

    pub(crate) fn host(&self, source: &str) -> Option<Arc<dyn ToolHost>> {
        self.tool_host.get(source).cloned()
    }

    pub(crate) fn build(
        self: &Arc<Self>,
        tool_name: &str,
        call_id: Option<&str>,
        params: Option<&Value>,
        contexts: Arc<Contexts>,
    ) -> Result<Box<dyn Job>> {
        if params.is_none() && !contexts.entries().iter().any(Context::is_message) {
            return Err(CoreError::Denied("input content is empty".into()));
        }
        let id = ToolId::from_name(tool_name)
            .filter(|id| id.is_valid())
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool_name}")))?;
        if id.source() == MODEL_SOURCE {
            let model = self
                .models
                .get(id.name())
                .ok_or_else(|| CoreError::Denied(format!("unknown model: {tool_name}")))?;
            if params.is_some() {
                return Err(CoreError::Denied(format!(
                    "tool request cannot launch model {tool_name}"
                )));
            }
            return Ok(Box::new(ModelJob::new(
                contexts,
                Arc::clone(model),
                Arc::clone(self),
            )));
        }
        let host = self
            .host(id.source())
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool_name}")))?;
        let tool = host
            .list_tools()
            .into_iter()
            .find(|tool| tool.name == id.name())
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool_name}")))?;
        let call_id =
            call_id.ok_or_else(|| CoreError::Denied(format!("missing call_id for {tool_name}")))?;
        let Some(params) = params else {
            return Err(CoreError::Denied(format!("missing params for {tool_name}")));
        };
        self.validate_params(&id, &tool, params)?;
        Ok(Box::new(ToolCallJob::new(
            call_id.to_owned(),
            id.name().to_owned(),
            params.clone(),
            host,
        )))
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
        Context, Contexts, CoreError, ModelTool, Result, Router, Spawn, Step, Tool, ToolHost,
    };
    use crate::jobs::TaskContext;
    use crate::tree::event::Event;
    use ai::{AdapterType, Content, Message, Model, Role};
    use async_trait::async_trait;
    use schemars::schema_for;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    fn model(name: &str, adapter: AdapterType) -> ModelTool {
        ModelTool {
            name: name.into(),
            description: String::new(),
            model: Model::new("provider-model", "", adapter, "", ""),
        }
    }

    struct Host {
        source: &'static str,
        tool: Mutex<Tool>,
    }

    impl Host {
        fn new(source: &'static str) -> Self {
            Self {
                source,
                tool: Mutex::new(Tool {
                    name: "echo".into(),
                    description: String::new(),
                    input: Some(schema_for!(String)),
                    mode: false,
                    fork: false,
                    approval: false,
                }),
            }
        }
    }

    #[async_trait]
    impl ToolHost for Host {
        fn source(&self) -> &str {
            self.source
        }

        fn list_tools(&self) -> Vec<Tool> {
            vec![self.tool.lock().unwrap().clone()]
        }

        async fn call(&self, tool: &str, arguments: Value) -> Result<Value> {
            Ok(json!({ "source": self.source, "tool": tool, "params": arguments }))
        }
    }

    #[test]
    fn selection_prefers_the_first_valid_llm_then_the_first_valid_fallback() {
        let mut router = Router::new();
        router
            .model(model("!invalid", AdapterType::OpenAICompletion))
            .unwrap();
        assert_eq!(router.pick_model_tool(), None);

        for name in ["z-ocr", "a-ocr"] {
            router.model(model(name, AdapterType::DeepSeekOcr)).unwrap();
        }
        assert_eq!(
            router.pick_model_tool().as_deref(),
            Some("agent_model_m_a-ocr")
        );

        for name in ["z-chat", "b-chat"] {
            router
                .model(model(name, AdapterType::OpenAIResponses))
                .unwrap();
        }
        assert_eq!(
            router.pick_model_tool().as_deref(),
            Some("agent_model_m_b-chat")
        );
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
        for source in ["files", "agent_model"] {
            assert!(matches!(router.tool_host(Arc::new(Host::new(source))),
                Err(CoreError::ToolNameConflict { name }) if name == source));
        }
        assert!(router.host("agent_model").is_none());
    }

    #[tokio::test]
    async fn jobs_for_the_same_local_tool_name_call_the_requested_host() {
        let mut router = Router::new();
        for source in ["files", "notes"] {
            router.tool_host(Arc::new(Host::new(source))).unwrap();
        }
        let router = Arc::new(router);
        for source in ["notes", "files"] {
            let name = format!("{source}_m_echo");
            let job = router
                .build(
                    &name,
                    Some("c"),
                    Some(&json!("hello")),
                    Arc::new(Contexts::default()),
                )
                .unwrap();
            let (tx, mut rx) = mpsc::channel(4);
            job.run(
                TaskContext {
                    node: 2,
                    job: 1,
                    cancel: CancellationToken::new(),
                },
                tx,
            )
            .await;
            let Event::Completed { result, .. } = rx.try_recv().unwrap() else {
                panic!("expected a result for {name}");
            };
            let expected = json!({ "source": source, "tool": "echo", "params": "hello" });
            assert_eq!(
                result,
                Message::new(Role::Tool, vec![Content::new_tool_result("c", expected)])
            );
        }
    }

    #[test]
    fn registered_rules_read_their_models_context_and_invalid_rules_are_skipped() {
        let mut router = Router::new();
        for (name, provider_name) in [("chat", "llm-a"), ("summary", "llm-b")] {
            let mut tool = model(name, AdapterType::OpenAICompletion);
            tool.model.name = provider_name.into();
            tool.model.rule_str =
                Some(r#"[{"kind":"compute","path":"model","expr":"$ctx.name"}]"#.into());
            router.model(tool).unwrap();
        }
        let mut invalid = model("baseline", AdapterType::OpenAICompletion);
        invalid.model.rule_str = Some(r#"[{"kind":"unknown_operation"}]"#.into());
        router.model(invalid).unwrap();

        for (name, expected) in [("summary", "llm-b"), ("chat", "llm-a")] {
            let registered = &router.models[name];
            let mut body = json!({"model": "initial"});
            registered
                .rules()
                .unwrap()
                .apply(&mut body, registered.context())
                .unwrap();
            assert_eq!(body["model"], expected);
        }
        assert_eq!(
            router.pick_model_tool().as_deref(),
            Some("agent_model_m_baseline")
        );
        assert!(router.models["baseline"].rules().is_none());
    }

    #[test]
    fn plan_preserves_call_order_and_normalizes_multimodal_model_input() {
        let mut router = Router::new();
        router
            .model(model("chat", AdapterType::OpenAICompletion))
            .unwrap();
        let tool = "agent_model_m_chat";
        let image = Content::new_image("aW1n");
        let audio = Content::new_audio("YXVk", "wav");
        let file = Content::new_file("ZG9j", None);
        let arguments = json!({
            "params": [image, Content::new_text("first"), audio, Content::new_text("second"), file],
            "mode": "background", "fork": true
        });
        let plan = router.plan(&Message::new(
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
            Step::Spawn(Spawn::ModelRun(run)),
            Step::Deny { call_id: empty, .. },
        ] = plan.steps.as_slice()
        else {
            panic!("unexpected plan: {:?}", plan.steps);
        };
        assert_eq!(unknown, "unknown");
        assert_eq!(empty, "empty");
        assert_eq!(run.call_id.as_deref(), Some("child"));
        assert_eq!(run.tool, tool);
        assert!(run.detached && run.fork);
        assert_eq!(
            json!(run.input),
            json!([image, Content::new_text("first\n\nsecond"), audio, file])
        );
    }

    #[test]
    fn external_calls_use_declared_options_and_require_valid_arguments() {
        let host = Arc::new(Host::new("local"));
        let mut router = Router::new();
        router.tool_host(host.clone()).unwrap();
        let tool = "local_m_echo";
        let args = r#"{"params":"hello"}"#;
        for (id, invalid) in [
            (" ", Some(args)),
            ("c", None),
            ("c", Some("{")),
            ("c", Some("{}")),
            ("c", Some(r#"{"params":3}"#)),
            ("c", Some(r#"{"params":"hello","extra":1}"#)),
            ("c", Some(r#"{"params":"hello","mode":"background"}"#)),
            ("c", Some(r#"{"params":"hello","fork":true}"#)),
            ("c", Some(r#"{"params":"hello","approval":true}"#)),
        ] {
            assert!(
                matches!(router.decide(id, tool, invalid), Err(CoreError::Denied(_))),
                "{id:?} {invalid:?}"
            );
        }
        {
            let mut declaration = host.tool.lock().unwrap();
            declaration.fork = true;
            declaration.mode = true;
            declaration.approval = true;
        }
        for (arguments, flags) in [
            (args, (false, false, false)),
            (r#"{"params":"hello","fork":true}"#, (true, false, false)),
            (
                r#"{"params":"hello","mode":"background"}"#,
                (false, true, false),
            ),
            (
                r#"{"params":"hello","approval":true}"#,
                (false, false, true),
            ),
        ] {
            let Step::Spawn(Spawn::ToolCall(call)) =
                router.decide("c", tool, Some(arguments)).unwrap()
            else {
                panic!("expected an external tool call for {arguments}");
            };
            assert_eq!(
                (call.fork, call.detached, call.suspended),
                flags,
                "{arguments}"
            );
            assert_eq!(call.tool, tool);
            assert_eq!(call.call_id, "c");
            assert_eq!(call.call_params, Some(json!("hello")));
        }
    }

    #[test]
    fn a_stored_request_cannot_supply_missing_tool_job_params() {
        let mut router = Router::new();
        router.tool_host(Arc::new(Host::new("local"))).unwrap();
        let router = Arc::new(router);
        let user = Context::message(
            1,
            Message::new(Role::User, vec![Content::new_text("echo hello")]),
        );
        let call = Content::new_tool_req("c", "local_m_echo", Some(r#"{"params":"hello"}"#));
        let mut request = Context::message(1, Message::new(Role::Assistant, vec![call]));
        request.parent_id = Some(user.id.clone());
        let mut contexts = Contexts::default();
        assert!(contexts.push(user));
        assert!(contexts.push(request));
        assert!(matches!(
            router.build("local_m_echo", Some("c"), None, Arc::new(contexts)),
            Err(CoreError::Denied(reason)) if reason.contains("missing params")
        ));
    }

    #[test]
    fn building_a_planned_tool_call_revalidates_the_current_schema() {
        let host = Arc::new(Host::new("local"));
        let mut router = Router::new();
        router.tool_host(host.clone()).unwrap();
        let router = Arc::new(router);
        let request = Content::new_tool_req("c", "local_m_echo", Some(r#"{"params":"hello"}"#));
        let plan = router.plan(&Message::new(Role::Assistant, vec![request]));
        let [Step::Spawn(Spawn::ToolCall(call))] = plan.steps.as_slice() else {
            panic!("unexpected plan: {:?}", plan.steps);
        };
        let build = |params: &Value| {
            router.build(
                &call.tool,
                Some(&call.call_id),
                Some(params),
                Arc::new(Contexts::default()),
            )
        };
        let params = call.call_params.as_ref().unwrap();
        assert!(build(params).is_ok());
        host.tool.lock().unwrap().input = Some(schema_for!(u32));
        assert!(matches!(build(params), Err(CoreError::Denied(_))));
        assert!(build(&json!(42)).is_ok());
    }
}
