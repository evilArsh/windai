use super::error::{CoreError, Result};
use super::jobs::{Job, model::ModelJob, toolcall::ToolCallJob};
use super::tree::plan::{Input, Plan, Spawn, Step};
use crate::tools::{self, MODEL_SOURCE, ModelTool, Tool, ToolArg, ToolHost, ToolId};
use ai::{Content, Message, Tools};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone)]
pub struct Resource {
    pub source: String,
    pub content: String,
}

#[derive(Clone, Default)]
pub struct Router {
    models: BTreeMap<String, ModelTool>,
    resources: BTreeMap<String, Vec<Resource>>,
    tool_host: BTreeMap<String, Arc<dyn ToolHost>>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn model(&mut self, model: ModelTool) -> Result<&mut Self> {
        let name = model.name.clone();
        if self.models.contains_key(&model.name) {
            return Err(CoreError::ToolNameConflict { name });
        }
        self.models.insert(name, model);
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
        let models: Vec<Tool> = self.models.values().map(ModelTool::as_tool).collect();
        tools::declaration(MODEL_SOURCE, &models)
            .into_iter()
            .chain(self.tool_host.values().flat_map(|host| {
                let tools = host.list_tools();
                tools::declaration(host.source(), &tools)
            }))
            .collect()
    }

    pub fn resources(&self) -> impl Iterator<Item = &Resource> {
        self.resources.values().flatten()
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
        let input = if id.source() == MODEL_SOURCE {
            Input::Content(content_input(arg.params)?)
        } else {
            tools::validate(tool, &arg.params, declared.input.as_ref())?;
            Input::Args(arg.params)
        };
        Ok(Step::Spawn(Spawn {
            call_id: call_id.to_owned(),
            tool: tool.to_owned(),
            input,
            detached: arg.mode.unwrap_or_default().is_background(),
            fork: arg.fork.unwrap_or_default(),
            suspended,
        }))
    }

    fn tool_of(&self, id: &ToolId) -> Option<Tool> {
        if id.source() == MODEL_SOURCE {
            self.models.get(id.name()).map(ModelTool::as_tool)
        } else {
            self.host(id.source())?
                .list_tools()
                .into_iter()
                .find(|tool| tool.name == id.name())
        }
    }

    /// pick a default LLM model as tool,
    /// otherwise another no-LLM model, or None if no model
    pub(crate) fn pick_model_tool(&self) -> Option<String> {
        let mut fallback = None;
        for model in self.models.values() {
            let id = ToolId::new(&model.name, MODEL_SOURCE);
            let name = match id.unique_name() {
                Ok(name) => name,
                Err(error) => {
                    log::warn!("{error}, model skipped");
                    continue;
                }
            };
            if model.model.adapter.is_llm() {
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
        task_pending: &[Message],
        contexts: &[Message],
    ) -> Result<Box<dyn Job>> {
        if task_pending.is_empty() && params.is_none() {
            return Err(CoreError::Denied("input content is empty".into()));
        }
        let id = ToolId::from_name(tool_name)
            .filter(|id| id.is_valid())
            .ok_or_else(|| CoreError::Denied(format!("unknown tool: {tool_name}")))?;
        if id.source() == MODEL_SOURCE {
            let model = &self
                .models
                .get(id.name())
                .ok_or_else(|| CoreError::Denied(format!("unknown model: {tool_name}")))?
                .model;
            if params.is_some() {
                return Err(CoreError::Denied(format!(
                    "tool request cannot launch model {tool_name}"
                )));
            }
            return Ok(Box::new(ModelJob::new(
                task_pending,
                contexts,
                model.clone(),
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
        let params =
            params.ok_or_else(|| CoreError::Denied(format!("missing params for {tool_name}")))?;
        tools::validate(tool_name, params, tool.input.as_ref())?;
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
