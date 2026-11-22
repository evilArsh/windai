use super::tool::{Catalog, Source, Spec};
use crate::error::{CoreError, Result};
use crate::jobs::Task;
use crate::jobs::dsocr::DsOcrTask;
use crate::jobs::llm::LlmTask;
use crate::jobs::mcpcall::McpCallTask;
use crate::jobs::toolcall::ToolCallTask;
use crate::tool::{ROUTE_MCP_CALL, ROUTE_TOOL_CALL};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use wind_ai::{Adapter, Content, Message, Model, adapter_of};

pub struct Route {
    pub name: String,
    pub model: Model,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
}

impl Route {
    fn spec(&self) -> Option<Spec> {
        Some(Spec {
            name: self.name.clone(),
            description: Some(self.description.clone()?),
            parameters: Some(serde_json::from_value(self.input_schema.clone()?).ok()?),
            source: Source::Route(self.name.clone()),
        })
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

    fn build_tool_call(&self, input: &[Message]) -> Result<Box<dyn Task>> {
        let (call_id, call_name, arguments) = first_call(input)?;
        let spec = self
            .tools
            .get(&call_name)
            .ok_or_else(|| CoreError::Internal(format!("unknown tool: {call_name}")))?;
        let Source::Builtin(builtin) = &spec.source else {
            return Err(CoreError::Internal(format!(
                "tool {call_name} is not a builtin"
            )));
        };
        Ok(Box::new(ToolCallTask::new(
            call_id,
            Arc::clone(builtin),
            arguments,
        )))
    }

    fn build_mcp_call(&self, input: &[Message]) -> Result<Box<dyn Task>> {
        let (call_id, call_name, arguments) = first_call(input)?;
        let spec = self
            .tools
            .get(&call_name)
            .ok_or_else(|| CoreError::Internal(format!("unknown tool: {call_name}")))?;
        let Source::Mcp { server, tool } = &spec.source else {
            return Err(CoreError::Internal(format!("tool {call_name} is not mcp")));
        };
        Ok(Box::new(McpCallTask::new(
            call_id,
            server.clone(),
            tool.clone(),
            arguments,
        )))
    }

    /// todo:
    /// 1. event bus hook
    /// 2. ruleset hook
    /// 3. mod (prompts,tools,skills,mcp,) hook
    pub fn build(
        &self,
        name: Option<&str>,
        contexts: &[Message],
        input: Vec<Message>,
    ) -> Result<Box<dyn Task>> {
        if input.is_empty() {
            return Err(CoreError::Internal("input content is empty".to_string()));
        }
        match name {
            Some(ROUTE_TOOL_CALL) => return self.build_tool_call(&input),
            Some(ROUTE_MCP_CALL) => return self.build_mcp_call(&input),
            _ => {}
        }
        let (entry, adapter) = match name {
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
