use super::tool::{Catalog, Source, Spec, arguments_schema};
use crate::error::{CoreError, Result};
use crate::jobs::Task;
use crate::jobs::dsocr::DsOcrTask;
use crate::jobs::llm::LlmTask;
use crate::jobs::mcpcall::McpCallJob;
use crate::jobs::toolcall::ToolCallJob;
use crate::tool::{ROUTE_MCP_CALL, ROUTE_TOOL_CALL};
use schemars::Schema;
use serde_json::Value;
use std::collections::HashMap;
use wind_ai::{Adapter, Content, Message, Model, adapter_of};

pub struct Route {
    pub name: String,
    pub model: Model,
    pub description: Option<String>,
    pub input_schema: Option<Schema>,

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
    fn spec(&self) -> Option<Spec> {
        Some(Spec {
            name: self.name.clone(),
            description: Some(self.description.clone()?),
            parameters: Some(self.parameters()),
            source: Source::Route(self.name.clone()),
        })
    }

    fn parameters(&self) -> Schema {
        arguments_schema(self.input_schema.clone(), self.mode, self.fork)
    }
}

pub struct Router {
    entries: HashMap<String, Route>,
    tools: Catalog,
}

impl Router {
    pub fn new(entries: Vec<Route>) -> Self {
        let mut router = Self {
            entries: HashMap::new(),
            tools: Catalog::new(),
        };
        for entry in entries {
            router.register(entry);
        }
        router
    }

    pub fn register(&mut self, entry: Route) {
        if self.entries.contains_key(&entry.name) {
            log::warn!("duplicate entry: {}, covered", entry.name);
        }
        if let Some(spec) = entry.spec()
            && let Err(error) = self.tools.register(spec)
        {
            log::warn!("tool {} is not declared: {error}", entry.name);
        }
        self.entries.insert(entry.name.clone(), entry);
    }

    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.entries.values()
    }

    pub fn catalog(&self) -> &Catalog {
        &self.tools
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
            Source::ToolCall(caller) => Some(Ok(Box::new(ToolCallJob::new(
                call_id,
                caller.clone(),
                arguments,
            )))),
            // todo: mcp registry inject
            Source::McpCall(caller) => Some(Ok(Box::new(McpCallJob::new(
                call_id,
                caller.clone(),
                arguments,
            )))),
            Source::Route(_) => None,
        }
    }

    /// todo:
    /// 1. event bus hook
    /// 2. ruleset hook
    /// 3. mod (prompts,tools,skills,mcp,) hook
    pub fn build(
        &self,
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
        let (entry, adapter) = match route_name {
            Some(name) => {
                let entry = self
                    .entries
                    .get(name)
                    .ok_or_else(|| CoreError::Internal(format!("unknown entry: {name}")))?;
                (entry, adapter_of(entry.model.adapter))
            }
            // 默认情况,随机取一个 LLM 路由
            None => self
                .entries
                .values()
                .find_map(|entry| match adapter_of(entry.model.adapter) {
                    adapter @ Adapter::Chat(_) => Some((entry, adapter)),
                    Adapter::Ocr(_) => None,
                })
                .ok_or_else(|| CoreError::Internal("no chat route found".to_string()))?,
        };
        let tools = self.tools.declarations();

        match adapter {
            Adapter::Chat(chat) => Ok(Box::new(LlmTask::new(
                chat,
                contexts,
                entry.model.clone(),
                tools,
            )?)),
            Adapter::Ocr(ocr) => {
                let mut inputs = input.into_iter().flat_map(|message| message.content);
                let content = inputs
                    .next()
                    .ok_or_else(|| CoreError::Internal("input content is empty".to_string()))?;
                let extra = inputs.count();
                if extra > 0 {
                    log::warn!(
                        "[router] entry {} takes one input, dropping {} extra",
                        entry.name,
                        extra
                    );
                }
                // todo: 接入更多ocr
                Ok(Box::new(DsOcrTask::new(ocr, content, entry.model.clone())))
            }
        }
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
