use super::tool::{Catalog, Mode, Source, Spec};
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

/// 一条 LLM 路由, 同时可作为工具声明给模型
pub struct Route {
    pub name: String,
    pub model: Model,
    /// 作为工具时的描述, 缺省时不声明
    pub description: Option<String>,
    /// 作为工具时的参数 schema, 缺省时不声明
    pub input_schema: Option<Value>,
    pub strict: Option<bool>,
    /// 模型未指定时的调用模式
    pub mode: Mode,
}

impl Route {
    /// 描述与参数齐备时才成为工具
    fn spec(&self) -> Option<Spec> {
        Some(Spec {
            name: self.name.clone(),
            description: Some(self.description.clone()?),
            parameters: Some(self.input_schema.clone()?),
            strict: self.strict,
            mode: self.mode,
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
            log::warn!("[router] tool {} is not declared: {error}", entry.name);
        }
        self.entries.insert(entry.name.clone(), entry);
    }

    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.entries.values()
    }

    pub fn catalog(&self) -> &Catalog {
        &self.tools
    }

    /// 参数中的调用id与工具名, 参数已剥离调用模式
    fn build_tool_call(&self, input: &[Content]) -> Result<Box<dyn Task>> {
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

    fn build_mcp_call(&self, input: &[Content]) -> Result<Box<dyn Task>> {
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
        contexts: &mut Vec<Message>,
        input: Vec<Content>,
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
                input,
                entry.model.clone(),
                tools,
            )?)),
            Adapter::Ocr(ocr) => {
                let mut inputs = input.into_iter();
                let content = inputs
                    .next()
                    .ok_or_else(|| CoreError::Internal("input content is empty".to_string()))?;
                if inputs.len() > 0 {
                    log::warn!(
                        "[router] entry {} takes one input, dropping {} extra",
                        entry.name,
                        inputs.len()
                    );
                }
                Ok(Box::new(DsOcrTask::new(ocr, content, entry.model.clone())))
            }
        }
    }
}

fn first_call(input: &[Content]) -> Result<(String, String, Value)> {
    let Some((call_id, call_name, call_arguments)) =
        input.iter().find_map(|content| match content {
            Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
            } => Some((call_id.clone(), call_name.clone(), call_arguments.clone())),
            _ => None,
        })
    else {
        return Err(CoreError::Internal(
            "tool call input is missing".to_string(),
        ));
    };
    let arguments = if call_arguments.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&call_arguments)
            .map_err(|error| CoreError::Internal(format!("invalid arguments: {error}")))?
    };
    Ok((call_id, call_name, arguments))
}
