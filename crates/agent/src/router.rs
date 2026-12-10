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
