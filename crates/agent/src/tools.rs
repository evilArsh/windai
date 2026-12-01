use super::error::{CoreError, Result};
use crate::router::Router;
use async_trait::async_trait;
use schemars::{Schema, schema_for};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use wind_ai::{Content, FunctionTool, Message, Role, Tools};

pub mod fs;
pub mod skills;

const NAME_MAX: usize = 64;

/// 模型可见的一条工具声明
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: String,
    /// 业务参数 schema, None 表示不施加约束
    pub input: Option<Schema>,
    /// 是否允许模型选择运行模式
    ///
    /// 开启后可选择同步或后台执行，关闭或未指定时同步执行
    pub mode: bool,
    /// 是否允许模型选择继承父节点上下文
    ///
    /// 开启后可选择复制父节点上下文，关闭或未指定时不复制
    pub fork: bool,
    /// 是否允许模型根据上下文决定本次调用需要审批
    ///
    /// 开启后可请求人工审批，未请求或明确选择 false 时直接执行
    pub approval: bool,
}

impl Tool {
    pub(crate) fn declaration(&self) -> Tools {
        let input = match &self.input {
            Some(schema) => schema.as_value().clone(),
            None => Value::Bool(true),
        };
        Tools::Function(FunctionTool {
            name: self.name.clone(),
            description: Some(self.description.clone()),
            parameters: Some(arguments_schema(input, self.mode, self.fork, self.approval).into()),
        })
    }

    pub(crate) fn check(&self) -> Result<()> {
        check_name(&self.name)?;
        if let Some(input) = &self.input {
            jsonschema::validator_for(input.as_value()).map_err(|error| {
                CoreError::Denied(format!("invalid tool schema for {}: {error}", self.name))
            })?;
        }
        Ok(())
    }

    pub(crate) fn validate(&self, params: &Value) -> Result<()> {
        let Some(input) = &self.input else {
            return Ok(());
        };
        jsonschema::validator_for(input.as_value())
            .map_err(|error| {
                CoreError::Denied(format!("invalid tool schema for {}: {error}", self.name))
            })?
            .validate(params)
            .map_err(|error| CoreError::Denied(format!("invalid tool params: {error}")))
    }

    fn validate_call(&self, name: &str, params: &Value) -> Result<()> {
        if self.name != name {
            return Err(CoreError::Denied(format!("unknown tool: {name}")));
        }
        self.validate(params)
    }
}

#[async_trait]
pub trait ToolHost: Send + Sync {
    async fn call(&self, tool: &str, arguments: Value) -> Result<Value>;
    fn list_tools(&self) -> Vec<Tool>;
    fn get(&self, name: &str) -> Option<&Tool>;
}

pub trait ModHost: ToolHost {
    fn skills(&self) -> Vec<Skill>;
    fn prompts(&self) -> Vec<String>;
}

/// 一个技能的元数据
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// SKILL.md 的绝对路径
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    #[serde(rename = "allowed-tools", skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<String>,
}

/// 内建工具可以使用的其它 Host
#[derive(Clone, Default)]
pub struct BuiltinContext {
    module: Option<Arc<dyn ModHost>>,
    mcp: Option<Arc<dyn ToolHost>>,
}

impl BuiltinContext {
    pub(crate) fn new(module: Option<Arc<dyn ModHost>>, mcp: Option<Arc<dyn ToolHost>>) -> Self {
        Self { module, mcp }
    }

    pub fn module(&self) -> Option<&Arc<dyn ModHost>> {
        self.module.as_ref()
    }

    pub fn mcp(&self) -> Option<&Arc<dyn ToolHost>> {
        self.mcp.as_ref()
    }
}

/// 全部内建工具的统一加载结构
#[derive(Clone)]
pub struct BuiltinHost {
    tools: BTreeMap<String, BuiltinEntry>,
    hosts: Vec<BuiltinRegistration>,
    context: BuiltinContext,
}

#[derive(Clone)]
struct BuiltinEntry {
    tool: Tool,
    host_index: usize,
}

/// 一个内建工具 Host 的构造入口
pub(crate) type Factory = fn(&BuiltinContext) -> Arc<dyn ToolHost>;

#[derive(Clone)]
struct BuiltinRegistration {
    factory: Arc<dyn Fn(&BuiltinContext) -> Arc<dyn ToolHost> + Send + Sync>,
    host: Arc<dyn ToolHost>,
}

impl BuiltinHost {
    pub fn new() -> Self {
        let mut builtin = Self {
            tools: BTreeMap::new(),
            hosts: Vec::new(),
            context: BuiltinContext::default(),
        };
        for factory in fs::factories().into_iter().chain(skills::factories()) {
            builtin
                .register(factory)
                .expect("register the builtin tools");
        }
        builtin
    }

    pub fn register<F>(&mut self, factory: F) -> Result<&mut Self>
    where
        F: Fn(&BuiltinContext) -> Arc<dyn ToolHost> + Send + Sync + 'static,
    {
        let host = factory(&self.context);
        let tools = host.list_tools();
        let mut names = BTreeSet::new();
        for tool in &tools {
            tool.check()?;
            if self.tools.contains_key(&tool.name) || !names.insert(&tool.name) {
                return Err(CoreError::RouteNameConflict {
                    name: tool.name.clone(),
                });
            }
        }
        let host_index = self.hosts.len();
        for tool in tools {
            self.tools
                .insert(tool.name.clone(), BuiltinEntry { tool, host_index });
        }
        self.hosts.push(BuiltinRegistration {
            factory: Arc::new(factory),
            host,
        });
        Ok(self)
    }

    pub(crate) fn inject(&mut self, context: BuiltinContext) {
        for registration in &mut self.hosts {
            registration.host = (registration.factory)(&context);
        }
        self.context = context;
    }
}

impl Default for BuiltinHost {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolHost for BuiltinHost {
    async fn call(&self, tool: &str, arguments: Value) -> Result<Value> {
        let entry = self
            .tools
            .get(tool)
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool}")))?;
        entry.tool.validate(&arguments)?;
        let host = &self
            .hosts
            .get(entry.host_index)
            .ok_or_else(|| CoreError::Denied(format!("execution host not found, tool: {tool} ")))?
            .host;

        host.call(tool, arguments).await
    }

    fn list_tools(&self) -> Vec<Tool> {
        self.tools
            .values()
            .map(|entry| entry.tool.clone())
            .collect()
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name).map(|entry| &entry.tool)
    }
}

/// Arguments of one tool call
#[derive(Debug, Default, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolArg {
    /// Wait for the result (sync) or keep going and read the result later (background).
    #[serde(
        default,
        deserialize_with = "provided",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Mode")]
    pub mode: Option<Mode>,
    pub params: Value,
    /// Run the task on its own copy of the current conversation.
    #[serde(
        default,
        deserialize_with = "provided",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub fork: Option<bool>,
    /// Set to true when this call needs human approval before execution; omit otherwise.
    #[serde(
        default,
        deserialize_with = "provided",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub approval: Option<bool>,
}

fn provided<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// How the tool call runs
#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Default,
    strum::AsRefStr,
    strum::EnumString,
    schemars::JsonSchema,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Execute the tool call synchronously.
    #[default]
    Sync,
    /// Execute the tool call in the background (non-blocking).
    Background,
}

impl Mode {
    pub fn is_sync(&self) -> bool {
        matches!(self, Mode::Sync)
    }
    pub fn is_background(&self) -> bool {
        matches!(self, Mode::Background)
    }
}

pub(crate) fn arguments_schema(mut input: Value, mode: bool, fork: bool, approval: bool) -> Schema {
    let mut schema = schema_for!(ToolArg);
    if let Some(properties) = schema
        .pointer_mut("/properties")
        .and_then(Value::as_object_mut)
    {
        if let Some(object) = input.as_object_mut() {
            object
                .entry("$id")
                .or_insert_with(|| json!("urn:windai:tool-input"));
        }
        properties.insert("params".to_owned(), input);
        if !mode {
            properties.remove("mode");
        }
        if !fork {
            properties.remove("fork");
        }
        if !approval {
            properties.remove("approval");
        }
    }
    schema.insert("required".to_string(), json!(["params"]));
    schema
}

fn parse_arguments(arguments: Option<&str>) -> Result<ToolArg> {
    let arguments = arguments.ok_or_else(|| CoreError::Denied("missing tool arguments".into()))?;
    if !arguments.trim_start().starts_with('{') {
        return Err(CoreError::Denied("tool arguments must be an object".into()));
    }
    serde_json::from_str(arguments)
        .map_err(|error| CoreError::Denied(format!("invalid tool arguments: {error}")))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub(crate) fn check_name(name: &str) -> Result<()> {
    if !valid_name(name) {
        return Err(CoreError::Denied(format!("invalid tool name: {name}")));
    }
    Ok(())
}

pub(crate) fn stored_request(input: &[Message]) -> Option<(&str, &str, Option<&str>)> {
    let [
        Message {
            role: Role::User,
            content,
            ..
        },
    ] = input
    else {
        return None;
    };
    let [
        Content::ToolCallReq {
            call_id,
            call_name,
            call_arguments,
        },
    ] = content.as_slice()
    else {
        return None;
    };
    Some((call_id, call_name, call_arguments.as_deref()))
}

pub(crate) fn stored_call(input: &[Message]) -> Result<(&str, Value)> {
    let (_, call_name, arguments) = stored_request(input)
        .ok_or_else(|| CoreError::Denied("missing stored tool request".into()))?;
    let arguments =
        arguments.ok_or_else(|| CoreError::Denied("missing stored tool arguments".into()))?;
    let params = serde_json::from_str(arguments)
        .map_err(|error| CoreError::Denied(format!("invalid stored tool arguments: {error}")))?;
    Ok((call_name, params))
}

#[derive(Clone, Debug, Default)]
pub struct ToolPlan {
    pub calls: Vec<CallDecision>,
}

#[derive(Clone, Debug)]
pub enum CallDecision {
    Allow(PlannedCall),
    Suspend(PlannedCall),
    Deny { call_id: String, reason: String },
}

impl CallDecision {
    pub(crate) fn call_id(&self) -> &str {
        match self {
            Self::Allow(call) | Self::Suspend(call) => &call.call_id,
            Self::Deny { call_id, .. } => call_id,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlannedCall {
    pub call_id: String,
    pub call_name: String,
    pub input: Vec<Content>,
    pub mode: Mode,
    pub fork: bool,
}

pub fn build_plan(router: &Router, message: &Message) -> ToolPlan {
    let mut plan = ToolPlan::default();
    for content in &message.content {
        if let Content::ToolCallReq {
            call_id,
            call_name,
            call_arguments,
        } = content
        {
            let decision = decide(router, call_id, call_name, call_arguments.as_deref())
                .unwrap_or_else(|error| CallDecision::Deny {
                    call_id: call_id.clone(),
                    reason: error.to_string(),
                });
            plan.calls.push(decision);
        }
    }
    plan
}

fn decide(
    router: &Router,
    call_id: &str,
    name: &str,
    arguments: Option<&str>,
) -> Result<CallDecision> {
    if call_id.trim().is_empty() {
        return Err(CoreError::Denied("missing tool call ID".into()));
    }
    let resolved = router
        .resolve(name)
        .ok_or_else(|| CoreError::Denied(format!("unknown tool: {name}")))?;
    resolved.check()?;
    let tool = resolved.tool();
    let args = parse_arguments(arguments)?;
    let (mode, fork, allow_approval) = match tool {
        Some(tool) => (tool.mode, tool.fork, tool.approval),
        None => (true, true, true),
    };
    if args.mode.is_some() && !mode {
        return Err(CoreError::Denied(format!("{name} does not accept mode")));
    }
    if args.fork.is_some() && !fork {
        return Err(CoreError::Denied(format!("{name} does not accept fork")));
    }
    let approval = args.approval.unwrap_or_default();
    if approval && !allow_approval {
        return Err(CoreError::Denied(format!(
            "{name} does not accept approval"
        )));
    }
    let mode = args.mode.unwrap_or_default();
    let input = match tool {
        None => capability_input(args.params)?,
        Some(tool) => {
            tool.validate(&args.params)?;
            vec![Content::new_tool_req(
                call_id,
                name,
                Some(args.params.to_string()),
            )]
        }
    };
    let call = PlannedCall {
        call_id: call_id.into(),
        call_name: name.into(),
        input,
        mode,
        fork: args.fork.unwrap_or_default(),
    };
    Ok(if approval {
        CallDecision::Suspend(call)
    } else {
        CallDecision::Allow(call)
    })
}

fn capability_input(params: Value) -> Result<Vec<Content>> {
    let contents: Vec<Content> = serde_json::from_value(params)
        .map_err(|error| CoreError::Denied(format!("invalid route params: {error}")))?;
    if contents.is_empty() {
        return Err(CoreError::Denied("route params cannot be empty".into()));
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
    use super::*;
    use std::sync::Mutex;
    use wind_ai::{Content, Message, Role};

    struct EchoHost {
        calls: Mutex<Vec<(String, Value)>>,
    }

    #[async_trait]
    impl ToolHost for EchoHost {
        async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
            self.calls
                .lock()
                .unwrap()
                .push((name.to_string(), arguments.clone()));
            Ok(arguments)
        }

        fn list_tools(&self) -> Vec<Tool> {
            Vec::new()
        }

        fn get(&self, _: &str) -> Option<&Tool> {
            None
        }
    }

    #[tokio::test]
    async fn an_injected_tool_host_is_reachable_from_the_builtin_context() {
        let host = Arc::new(EchoHost {
            calls: Mutex::new(Vec::new()),
        });
        let context = BuiltinContext::new(None, Some(host.clone()));
        let value = context.mcp().unwrap().call("echo", json!(1)).await.unwrap();
        assert_eq!(value, json!(1));
        assert_eq!(
            host.calls.lock().unwrap().as_slice(),
            [("echo".to_string(), json!(1))]
        );
    }

    #[test]
    fn the_builtin_host_loads_every_tool() {
        let host = BuiltinHost::new();
        assert_eq!(
            host.list_tools()
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["fs_exec", "fs_read", "fs_scan", "fs_write", "skills_list"]
        );
    }

    struct ExtraHost {
        tools: Vec<Tool>,
        context: BuiltinContext,
    }

    impl ExtraHost {
        fn new(context: &BuiltinContext, names: &[&str]) -> Self {
            Self {
                tools: names
                    .iter()
                    .map(|name| Tool {
                        name: (*name).into(),
                        description: "Return the parameters and dependency availability".into(),
                        input: Some(json!({"type": "object"}).try_into().unwrap()),
                        mode: false,
                        fork: false,
                        approval: false,
                    })
                    .collect(),
                context: context.clone(),
            }
        }
    }

    #[async_trait]
    impl ToolHost for ExtraHost {
        async fn call(&self, tool: &str, arguments: Value) -> Result<Value> {
            Ok(json!({
                "tool": tool,
                "params": arguments,
                "mcp": self.context.mcp().is_some(),
            }))
        }

        fn list_tools(&self) -> Vec<Tool> {
            self.tools.clone()
        }

        fn get(&self, name: &str) -> Option<&Tool> {
            self.tools.iter().find(|tool| tool.name == name)
        }
    }

    #[tokio::test]
    async fn registered_builtins_dispatch_and_keep_context_per_clone() {
        let mut host = BuiltinHost::new();
        host.register(|context| Arc::new(ExtraHost::new(context, &["extra", "another"])))
            .unwrap();
        let original = host.clone();
        host.inject(BuiltinContext::new(
            None,
            Some(Arc::new(EchoHost {
                calls: Mutex::new(Vec::new()),
            })),
        ));
        for name in ["extra", "another"] {
            assert!(host.get(name).is_some());
            assert!(host.list_tools().iter().any(|tool| tool.name == name));
            assert_eq!(
                host.call(name, json!({"value": 7})).await.unwrap(),
                json!({"tool": name, "params": {"value": 7}, "mcp": true})
            );
            assert_eq!(
                original.call(name, json!({})).await.unwrap(),
                json!({"tool": name, "params": {}, "mcp": false})
            );
        }
        assert!(host.call("extra", json!(null)).await.is_err());
        assert!(host.call("missing", json!({})).await.is_err());
        host.inject(BuiltinContext::default());
        assert_eq!(host.call("extra", json!({})).await.unwrap()["mcp"], false);
    }

    #[test]
    fn registering_invalid_or_duplicate_tools_is_atomic() {
        let mut host = BuiltinHost::new();
        let initial = host.list_tools();
        for names in [
            vec!["extra", "fs_read"],
            vec!["extra", "extra"],
            vec!["extra", "invalid name"],
        ] {
            assert!(
                host.register(move |context| Arc::new(ExtraHost::new(context, &names)))
                    .is_err()
            );
            assert_eq!(host.list_tools(), initial);
        }
        assert!(
            host.register(|context| {
                let mut extra = ExtraHost::new(context, &["extra"]);
                extra.tools[0].input = Some(json!({"type": "invalid"}).try_into().unwrap());
                Arc::new(extra)
            })
            .is_err()
        );
        assert_eq!(host.list_tools(), initial);
    }

    #[test]
    fn envelope_requires_params_and_rejects_null_controls() {
        let null = parse_arguments(Some(r#"{"params":null}"#)).unwrap();
        assert_eq!(null.params, json!(null));
        for invalid in [
            "{}",
            "[null, null, null]",
            r#"{"params":42,"mode":null}"#,
            r#"{"fork":null,"params":42}"#,
            r#"{"params":42,"other":true}"#,
        ] {
            assert!(parse_arguments(Some(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn stored_call_reads_business_arguments_without_unwrapping_params() {
        let message = |params: Option<&str>| {
            Message::new(
                Role::User,
                vec![Content::ToolCallReq {
                    call_id: "id".into(),
                    call_name: "echo".into(),
                    call_arguments: params.map(str::to_owned),
                }],
            )
        };
        assert_eq!(
            stored_call(&[message(Some(r#"{"params":false}"#))]).unwrap(),
            ("echo", json!({"params":false}))
        );
        assert_eq!(
            stored_call(&[message(Some("null"))]).unwrap(),
            ("echo", Value::Null)
        );
        for input in [
            vec![message(None)],
            vec![message(Some("{"))],
            vec![message(Some("null")), message(Some("null"))],
            vec![],
        ] {
            assert!(stored_call(&input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn stored_request_accepts_only_one_user_message_holding_one_tool_call() {
        let block = |id: &str| Content::ToolCallReq {
            call_id: id.into(),
            call_name: "read".into(),
            call_arguments: Some("null".into()),
        };
        for input in [
            vec![Message::new(Role::Assistant, vec![block("id")])],
            vec![Message::new(
                Role::User,
                vec![block("id"), Content::new_text("more")],
            )],
            vec![Message::new(Role::User, vec![block("id"), block("other")])],
            vec![
                Message::new(Role::User, vec![block("id")]),
                Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result("id", Value::Null)],
                ),
            ],
        ] {
            assert!(stored_request(&input).is_none(), "{input:?}");
        }
        let one = vec![Message::new(Role::User, vec![block("id")])];
        assert_eq!(stored_request(&one), Some(("id", "read", Some("null"))));
    }

    #[test]
    fn a_declaration_hides_disallowed_controls_and_keeps_the_business_schema() {
        let tool = Tool {
            name: "echo".into(),
            description: "echo arguments".into(),
            input: Some(
                json!({"$defs":{"value":{"type":"integer"}},"$ref":"#/$defs/value"})
                    .try_into()
                    .unwrap(),
            ),
            mode: false,
            fork: true,
            approval: false,
        };
        let Tools::Function(declaration) = tool.declaration();
        let validator =
            jsonschema::validator_for(declaration.parameters.as_ref().unwrap()).unwrap();
        for valid in [json!({"params":3}), json!({"params":3,"fork":false})] {
            assert!(validator.is_valid(&valid), "{valid}");
        }
        for invalid in [
            json!({}),
            json!({"params":3,"mode":"sync"}),
            json!({"params":3,"approval":true}),
            json!({"params":3,"fork":null}),
            json!({"params":"text"}),
        ] {
            assert!(!validator.is_valid(&invalid), "{invalid}");
        }
    }

    #[test]
    fn an_unconstrained_input_still_requires_params() {
        let tool = Tool {
            name: "echo".into(),
            description: String::new(),
            input: None,
            mode: true,
            fork: false,
            approval: true,
        };
        let Tools::Function(declaration) = tool.declaration();
        let validator =
            jsonschema::validator_for(declaration.parameters.as_ref().unwrap()).unwrap();
        assert!(validator.is_valid(&json!({"params":null})));
        assert!(validator.is_valid(&json!({"params":[1, "two"]})));
        assert!(!validator.is_valid(&json!({})));
    }

    #[test]
    fn declaration_checks_reject_invalid_names_and_schemas() {
        let mut tool = Tool {
            name: "ok_name".into(),
            description: String::new(),
            input: None,
            mode: true,
            fork: false,
            approval: true,
        };
        assert!(tool.check().is_ok());
        tool.name = "bad name".into();
        assert!(tool.check().is_err());
        tool.name = "x".repeat(NAME_MAX + 1);
        assert!(tool.check().is_err());
        tool.name = "ok_name".into();
        tool.input = Some(json!({"type": 42}).try_into().unwrap());
        assert!(tool.check().is_err());
        tool.input = None;
        assert!(tool.validate(&json!({"anything": true})).is_ok());
    }

    #[test]
    fn capability_input_keeps_media_and_merges_nonmedia_at_its_first_position() {
        let arguments = json!([
            {"kind":"image","content":"YWJj"},
            {"kind":"text","content":"first"},
            {"kind":"file","source":"https://example.org/example.pdf"},
            {"kind":"reasoning","content":"thinking","signature":"s"},
            {"kind":"audio","content":"AA==","format":"wav"},
            {"kind":"tool_call_req","call_id":"prior","call_name":"read","call_arguments":"{}"},
            {"kind":"tool_call_res","call_id":"prior","content":{"ok":true}},
            {"kind":"text","content":"last"}
        ]);
        let input = capability_input(arguments).unwrap();
        let [
            Content::Image { content },
            Content::Text { content: merged },
            Content::File { source, .. },
            Content::Audio { format, .. },
        ] = input.as_slice()
        else {
            panic!("unexpected input: {input:?}")
        };
        assert_eq!(content, "YWJj");
        assert_eq!(
            merged,
            concat!(
                "first\n\n",
                r#"{"kind":"reasoning","content":"thinking","signature":"s"}"#,
                "\n\n",
                r#"{"kind":"tool_call_req","call_id":"prior","call_name":"read","call_arguments":"{}"}"#,
                "\n\n",
                r#"{"kind":"tool_call_res","call_id":"prior","content":{"ok":true}}"#,
                "\n\nlast"
            )
        );
        assert_eq!(source.as_deref(), Some("https://example.org/example.pdf"));
        assert_eq!(format.as_deref(), Some("wav"));
        for empty in [json!([]), json!(null)] {
            assert!(capability_input(empty).is_err());
        }
    }
}
