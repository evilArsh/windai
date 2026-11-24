use super::tool::{Catalog, Source, Spec, arguments_schema};
use crate::error::{CoreError, Result};
use crate::jobs::Task;
use crate::jobs::dsocr::DsOcrTask;
use crate::jobs::llm::LlmTask;
use crate::jobs::mcpcall::McpCallJob;
use crate::jobs::toolcall::ToolCallJob;
use crate::tool::{BuiltinCaller, McpCaller, ROUTE_MCP_CALL, ROUTE_TOOL_CALL};
use nanoid::nanoid;
use rand::RngExt;
use schemars::Schema;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use wind_ai::{Adapter, Content, Message, Model, adapter_of};

const DUPLICATE_SUFFIX_LEN: usize = 10;

pub struct Route {
    pub name: String,
    pub model: Model,
    /// 该路由的功能的详细描述
    pub description: String,
    /// 是否开启路由运行模式
    ///
    /// 开启后, 该路由的任务可以被智能选择以 `Mode::Sync` 或者 `Mode::Background` 模式运行
    ///
    /// 如果不开启, 任务将默认以 `Mode::Sync` 执行
    pub mode: bool,

    /// 开启 fork 功能
    ///
    /// 开启后, 该路由的任务可以被智能选择以 `Mode::Sync` 或者 `Mode::Background` 模式运行
    ///
    /// 如果不开启, 任务运行时不会 fork 父 Agent 上下文
    pub fork: bool,
}

impl Route {
    fn spec(&self) -> Spec {
        Spec {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: Some(self.parameters()),
            source: Source::Route,
        }
    }

    fn parameters(&self) -> Schema {
        arguments_schema(Some(Content::input_schema().into()), self.mode, self.fork)
    }
}

#[derive(Default)]
pub struct Router {
    entries: HashMap<String, Route>,
    builtin: HashMap<String, Arc<dyn BuiltinCaller>>,
    mcp_caller: Option<Arc<dyn McpCaller>>,
    tools: Catalog,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_route(&mut self, entries: Vec<Route>) {
        for mut entry in entries {
            if self.entries.contains_key(&entry.name) {
                let name = self.unique_name(&entry.name);
                log::warn!("duplicate entry: {}, renamed to {name}", entry.name);
                entry.name = name;
            }
            // 能力路由入参形式固定, 并作为 tools 暴漏给外部
            if let Err(error) = self.tools.register(entry.spec()) {
                log::warn!("tool {} is not declared: {error}", entry.name);
            }
            self.entries.insert(entry.name.clone(), entry);
        }
    }

    /// 覆盖全部路由
    pub fn set_entries(&mut self, entries: Vec<Route>) {
        self.entries.clear();
        self.tools.remove_routes();
        self.register_route(entries);
    }

    pub fn register_builtin(&mut self, builtin: Arc<dyn BuiltinCaller>) {
        let name = builtin.name().to_string();
        let spec = Spec {
            name: name.clone(),
            description: builtin.description().to_string(),
            parameters: Some(arguments_schema(
                builtin.parameters(),
                builtin.mode(),
                builtin.fork(),
            )),
            source: Source::ToolCall,
        };
        if let Err(error) = self.tools.register(spec) {
            log::warn!("builtin tool {name} is not registered: {error}");
            return;
        }
        self.builtin.insert(name, builtin);
    }

    pub fn register_mcp(&mut self, registry: Arc<dyn McpCaller>) {
        self.mcp_caller = Some(registry)
    }

    pub fn spec(&self, name: &str) -> Option<&Spec> {
        self.tools.get(name)
    }

    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.entries.values()
    }

    /// todo:
    /// 1. event bus hook
    /// 2. ruleset hook
    /// 3. mod (prompts,tools,skills,mcp,) hook
    pub async fn build(
        &mut self,
        route_name: Option<&str>,
        contexts: &[Message],
        input: Vec<Message>,
    ) -> Result<Box<dyn Task>> {
        if input.is_empty() {
            return Err(CoreError::Internal("input content is empty".to_string()));
        }
        match route_name {
            Some(ROUTE_TOOL_CALL | ROUTE_MCP_CALL)
                if let Some(res) = self.build_tool_call(&input) =>
            {
                return res;
            }
            _ => {}
        }
        let (model, adapter) = match route_name {
            Some(name) => {
                let entry = self
                    .entries
                    .get(name)
                    .ok_or_else(|| CoreError::Internal(format!("unknown entry: {name}")))?;
                (entry.model.clone(), adapter_of(entry.model.adapter))
            }
            // 默认情况,随机取一个 LLM 路由, 没有 LLM 路由时随机取任意路由
            None => {
                let (entry, adapter) = self.random_entry()?;
                (entry.model.clone(), adapter)
            }
        };

        match adapter {
            Adapter::Chat(chat) => {
                self.refresh_mcp().await;
                let tools = self.tools.declarations();
                Ok(Box::new(LlmTask::new(chat, contexts, model, tools)?))
            }
            Adapter::Ocr(ocr) => {
                let inputs = input
                    .into_iter()
                    .flat_map(|message| message.content)
                    .collect();
                // todo: 接入更多ocr
                Ok(Box::new(DsOcrTask::new(ocr, inputs, model)))
            }
        }
    }

    async fn refresh_mcp(&mut self) {
        let Some(caller) = self.mcp_caller.as_deref() else {
            return;
        };
        self.tools.replace_mcp(caller.list_tools().await);
    }

    fn unique_name(&self, name: &str) -> String {
        let candidate = format!("{name}_{}", nanoid!(DUPLICATE_SUFFIX_LEN));
        if !self.entries.contains_key(&candidate) {
            return candidate;
        }
        loop {
            let candidate = format!("{name}_{}", nanoid!());
            if !self.entries.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn build_tool_call(&self, input: &[Message]) -> Option<Result<Box<dyn Task>>> {
        let (call_id, call_name, arguments) = match first_call(input) {
            Ok(res) => res,
            Err(err) => return Some(Err(err)),
        };
        let spec = match self
            .tools
            .get(&call_name)
            .ok_or_else(|| CoreError::Internal(format!("unknown tool: {call_name}")))
        {
            Ok(res) => res,
            Err(err) => return Some(Err(err)),
        };

        match &spec.source {
            Source::ToolCall => match self.builtin.get(&call_name) {
                Some(caller) => Some(Ok(Box::new(ToolCallJob::new(
                    call_id,
                    caller.clone(),
                    arguments,
                )))),
                None => Some(Err(CoreError::Internal(format!(
                    "tool caller not found: {call_name}"
                )))),
            },
            Source::McpCall => match &self.mcp_caller {
                Some(caller) => Some(Ok(Box::new(McpCallJob::new(
                    call_id,
                    call_name.clone(),
                    arguments,
                    caller.clone(),
                )))),
                None => Some(Err(CoreError::Internal(format!(
                    "mcp caller not found: {call_name}"
                )))),
            },
            Source::Route => None,
        }
    }

    /// 随机取一个 LLM 路由, 没有 LLM 路由时随机取任意路由
    fn random_entry(&self) -> Result<(&Route, Adapter)> {
        let mut chats = Vec::new();
        let mut others = Vec::new();
        for entry in self.entries.values() {
            let adapter = adapter_of(entry.model.adapter);
            if matches!(adapter, Adapter::Chat(_)) {
                chats.push((entry, adapter));
            } else {
                others.push((entry, adapter));
            }
        }
        let mut pool = if chats.is_empty() { others } else { chats };
        if pool.is_empty() {
            return Err(CoreError::Internal("no route found".to_string()));
        }
        Ok(pool.swap_remove(rand::rng().random_range(0..pool.len())))
    }
}

fn first_call(input: &[Message]) -> Result<(String, String, Value)> {
    let Some((call_id, call_name, call_arguments)) = input
        .iter()
        .flat_map(|message| message.content.iter())
        .find_map(|content| match content {
            Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
            } => Some((call_id, call_name, call_arguments)),
            _ => None,
        })
    else {
        return Err(CoreError::Internal(
            "tool call input is missing".to_string(),
        ));
    };
    let arguments = match call_arguments.as_deref().map(str::trim) {
        Some(arguments) if !arguments.is_empty() => serde_json::from_str(arguments)
            .map_err(|error| CoreError::Internal(format!("invalid arguments: {error}")))?,
        _ => Value::Null,
    };
    Ok((call_id.clone(), call_name.clone(), arguments))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;
    use wind_ai::{AdapterType, Role};

    fn route(name: &str, adapter: AdapterType) -> Route {
        Route {
            name: name.into(),
            model: Model::new(name, adapter, "http://localhost", ""),
            description: format!("{name} capability"),
            mode: false,
            fork: false,
        }
    }

    fn router(entries: Vec<Route>) -> Router {
        let mut router = Router::new();
        router.register_route(entries);
        router
    }

    struct Echo;

    #[async_trait::async_trait]
    impl BuiltinCaller for Echo {
        fn name(&self) -> &str {
            "echo"
        }

        fn description(&self) -> &str {
            "echo the arguments"
        }

        fn parameters(&self) -> Option<Value> {
            None
        }

        async fn call(&self, arguments: Value) -> Result<Value> {
            Ok(arguments)
        }
    }

    struct Mcp(&'static str);

    #[async_trait::async_trait]
    impl McpCaller for Mcp {
        async fn call(&self, _name: &str, arguments: Value) -> Result<Value> {
            Ok(arguments)
        }

        async fn list_tools(&self) -> Vec<Spec> {
            vec![Spec {
                name: self.0.into(),
                description: format!("{} tool", self.0),
                parameters: None,
                source: Source::McpCall,
            }]
        }
    }

    fn tool_call(name: &str) -> Vec<Message> {
        vec![Message::new(
            Role::Assistant,
            vec![Content::ToolCallReq {
                call_id: "call".into(),
                call_name: name.into(),
                call_arguments: Some("{\"params\":1}".into()),
            }],
        )]
    }

    fn user(value: &str) -> Message {
        Message::new(Role::User, vec![Content::new_text(value)])
    }

    #[test]
    fn default_entry_picks_a_random_chat_route() {
        let router = router(vec![
            route("chat-a", AdapterType::OpenAICompletion),
            route("chat-b", AdapterType::OpenAIResponses),
            route("ocr", AdapterType::DeepSeekOcr),
        ]);
        let mut names = BTreeSet::new();
        for _ in 0..64 {
            let (entry, adapter) = router.random_entry().unwrap();
            assert!(matches!(adapter, Adapter::Chat(_)));
            names.insert(entry.name.clone());
        }
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["chat-a", "chat-b"]);
    }

    #[test]
    fn default_entry_falls_back_to_any_route() {
        let router = router(vec![
            route("ocr-a", AdapterType::DeepSeekOcr),
            route("ocr-b", AdapterType::DeepSeekOcr),
        ]);
        let mut names = BTreeSet::new();
        for _ in 0..64 {
            let (entry, adapter) = router.random_entry().unwrap();
            assert!(matches!(adapter, Adapter::Ocr(_)));
            names.insert(entry.name.clone());
        }
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["ocr-a", "ocr-b"]);
    }

    #[test]
    fn default_entry_requires_a_route() {
        assert!(Router::new().random_entry().is_err());
    }

    #[test]
    fn duplicate_route_name_gets_a_random_suffix() {
        let mut router = router(vec![route("dup", AdapterType::OpenAICompletion)]);
        router.register_route(vec![route("dup", AdapterType::OpenAICompletion)]);
        let names = router
            .routes()
            .map(|route| route.name.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(names.len(), 2);
        assert!(names.contains("dup"));
        let renamed = names
            .iter()
            .find(|name| name.as_str() != "dup")
            .expect("renamed route");
        let suffix = renamed.strip_prefix("dup_").expect("suffix prefix");
        assert_eq!(suffix.len(), DUPLICATE_SUFFIX_LEN);
        assert!(router.spec(renamed).is_some());
        assert!(router.spec("dup").is_some());
    }

    #[test]
    fn duplicate_route_names_stay_unique() {
        let mut router = Router::new();
        for _ in 0..64 {
            router.register_route(vec![route("dup", AdapterType::DeepSeekOcr)]);
        }
        let names = router
            .routes()
            .map(|route| route.name.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(names.len(), 64);
    }

    #[test]
    fn route_declaration_requires_content_array_and_respects_mode_and_fork() {
        for enabled in [false, true] {
            let route = Route {
                name: "ocr".into(),
                model: Model::new("ocr", AdapterType::DeepSeekOcr, "http://localhost", ""),
                description: "Read a document".into(),
                mode: enabled,
                fork: enabled,
            };
            let declaration = serde_json::to_value(route.spec().declaration()).unwrap();
            let schema = &declaration["parameters"];
            assert_eq!(schema["required"], json!(["params"]));
            assert_eq!(schema["properties"]["params"]["type"], "array");
            let items = &schema["properties"]["params"]["items"];
            let variants = items["oneOf"].as_array().unwrap();
            let kinds = variants
                .iter()
                .filter_map(|variant| variant["properties"]["kind"]["const"].as_str())
                .collect::<Vec<_>>();
            assert_eq!(kinds, ["text", "image", "file", "audio"]);
            assert!(
                items["description"]
                    .as_str()
                    .is_some_and(|description| !description.is_empty())
            );
            assert_eq!(schema["properties"].get("mode").is_some(), enabled);
            assert_eq!(schema["properties"].get("fork").is_some(), enabled);
        }
    }

    #[test]
    fn builtin_is_declared_once_and_does_not_replace_an_existing_tool() {
        let mut router = router(vec![route("echo", AdapterType::OpenAICompletion)]);
        router.register_builtin(Arc::new(Echo));
        assert_eq!(router.spec("echo").unwrap().source, Source::Route);

        let mut router = Router::new();
        router.register_builtin(Arc::new(Echo));
        router.register_builtin(Arc::new(Echo));
        assert_eq!(router.spec("echo").unwrap().source, Source::ToolCall);
        assert_eq!(router.tools.declarations().len(), 1);
    }

    #[test]
    fn tool_call_without_a_caller_is_an_error() {
        let mut router = Router::new();
        router
            .tools
            .register(Spec {
                name: "builtin".into(),
                description: "builtin tool".into(),
                parameters: None,
                source: Source::ToolCall,
            })
            .unwrap();
        let error = router
            .build_tool_call(&tool_call("builtin"))
            .unwrap()
            .err()
            .unwrap();
        assert!(error.to_string().contains("tool caller not found"));
    }

    #[tokio::test]
    async fn chat_build_replaces_mcp_tools() {
        let mut router = router(vec![route("chat", AdapterType::OpenAICompletion)]);
        router.register_mcp(Arc::new(Mcp("remote")));

        router
            .build(Some("chat"), &[], vec![user("hi")])
            .await
            .unwrap();
        assert!(router.spec("remote").is_some());

        router.register_mcp(Arc::new(Mcp("other")));
        router
            .build(Some("chat"), &[], vec![user("hi")])
            .await
            .unwrap();
        assert!(router.spec("remote").is_none());
        assert!(router.spec("other").is_some());
    }

    #[tokio::test]
    async fn ocr_build_keeps_mcp_tools() {
        let mut router = router(vec![
            route("chat", AdapterType::OpenAICompletion),
            route("ocr", AdapterType::DeepSeekOcr),
        ]);
        router.register_mcp(Arc::new(Mcp("remote")));
        router
            .build(Some("chat"), &[], vec![user("hi")])
            .await
            .unwrap();
        assert!(router.spec("remote").is_some());

        router.register_mcp(Arc::new(Mcp("other")));
        router
            .build(Some("ocr"), &[], vec![user("hi")])
            .await
            .unwrap();
        assert!(router.spec("remote").is_some());
        assert!(router.spec("other").is_none());
    }
}
