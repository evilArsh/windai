use crate::error::{CoreError, Result};
use crate::jobs::Task;
use crate::jobs::dsocr::DsOcrTask;
use crate::jobs::llm::LlmTask;
use std::collections::HashMap;
use wind_ai::{Adapter, Content, Message, Model, adapter_of};

pub const ROUTE_TOOL_CALL: &str = "wind_tool_call";
pub const ROUTE_MCP_CALL: &str = "wind_mcp_call";

pub struct Route {
    pub name: String,
    pub model: Model,
    // pub description: String,
    // pub input_schema: fn() -> Value,
}

pub struct Router {
    entries: HashMap<String, Route>,
}

impl Router {
    pub fn new(entries: Vec<Route>) -> Self {
        let mut router = Self {
            entries: HashMap::new(),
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
        self.entries.insert(entry.name.clone(), entry);
    }

    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.entries.values()
    }

    /// todo:
    /// 子任务包含: llm,audio,video,ocr,tool_call,
    /// 其中任务类型又包括sync或background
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

        match adapter {
            Adapter::Chat(chat) => Ok(Box::new(LlmTask::new(
                chat,
                contexts,
                input,
                entry.model.clone(),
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
