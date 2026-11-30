use super::error::{CoreError, Result};
use super::jobs::{Task, dsocr::DsOcrJob, llm::LlmJob, toolcall::ToolCallJob};
use super::tools::{
    BuiltinContext, BuiltinHost, ModHost, Tool, ToolHost, check_name, stored_call, stored_request,
};
use crate::tree::Node;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use wind_ai::{Adapter, Content, Model, Tools, adapter_of};

/// 一次模型请求的入口
#[derive(Clone)]
pub struct Capability {
    pub name: String,
    pub description: String,
    pub model: Model,
}

impl Capability {
    fn tool(&self) -> Tool {
        let mut input = Content::input_schema();
        input.insert("minItems".into(), Value::from(1));
        Tool {
            name: self.name.clone(),
            description: self.description.clone(),
            input: Some(input),
            mode: true,
            fork: true,
            approval: true,
        }
    }
}

/// 工具名称的统一解析入口
#[derive(Clone)]
pub struct Router {
    capabilities: BTreeMap<String, Capability>,
    builtin: Option<BuiltinHost>,
    module: Option<Arc<dyn ModHost>>,
    mcp: Option<Arc<dyn ToolHost>>,
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

impl Router {
    pub fn new() -> Self {
        Self {
            capabilities: BTreeMap::new(),
            builtin: None,
            module: None,
            mcp: None,
        }
    }

    pub fn capability(&mut self, capability: Capability) -> Result<&mut Self> {
        check_name(&capability.name)?;
        if capability.description.trim().is_empty() {
            return Err(CoreError::Denied(format!(
                "capability {} requires a description",
                capability.name
            )));
        }
        if self.capabilities.contains_key(&capability.name) {
            return Err(CoreError::RouteNameConflict {
                name: capability.name,
            });
        }
        if self
            .builtin
            .as_ref()
            .is_some_and(|host| host.get(&capability.name).is_some())
        {
            return Err(CoreError::Denied(format!(
                "capability {} conflicts with a builtin tool",
                capability.name
            )));
        }
        self.capabilities
            .insert(capability.name.clone(), capability);
        Ok(self)
    }

    pub fn builtin(&mut self, builtin: Option<BuiltinHost>) -> &mut Self {
        let context = BuiltinContext::new(self.module.clone(), self.mcp.clone());
        self.builtin = builtin.map(|mut host| {
            host.inject(context);
            host
        });
        self
    }

    pub fn module(&mut self, module: Option<Arc<dyn ModHost>>) -> &mut Self {
        self.module = module;
        self.sync_builtin();
        self
    }

    pub fn mcp(&mut self, mcp: Option<Arc<dyn ToolHost>>) -> &mut Self {
        self.mcp = mcp;
        self.sync_builtin();
        self
    }

    fn sync_builtin(&mut self) {
        let context = BuiltinContext::new(self.module.clone(), self.mcp.clone());
        if let Some(builtin) = self.builtin.as_mut() {
            builtin.inject(context);
        }
    }

    pub fn tools(&self) -> Vec<Tools> {
        let mut names = BTreeSet::new();
        names.extend(self.capabilities.keys().cloned());
        if let Some(builtin) = &self.builtin {
            names.extend(builtin.list_tools().into_iter().map(|tool| tool.name));
        }
        if let Some(module) = &self.module {
            names.extend(module.list_tools().into_iter().map(|tool| tool.name));
        }
        if let Some(mcp) = &self.mcp {
            names.extend(mcp.list_tools().into_iter().map(|tool| tool.name));
        }
        names
            .into_iter()
            .filter_map(|name| self.declaration(&name))
            .collect()
    }

    fn declaration(&self, name: &str) -> Option<Tools> {
        let resolved = self.resolve(name)?;
        resolved.check().ok()?;
        match resolved {
            Resolved::Capability(capability) => Some(capability.tool().declaration()),
            Resolved::Builtin(_, tool) | Resolved::Module(_, tool) | Resolved::Mcp(_, tool) => {
                Some(tool.declaration())
            }
            Resolved::Conflict(_) => None,
        }
    }

    pub(crate) fn resolve(&self, name: &str) -> Option<Resolved<'_>> {
        let builtin = self
            .builtin
            .as_ref()
            .and_then(|host| host.get(name).map(|tool| (host, tool)));
        let capability = self.capabilities.get(name);
        if builtin.is_some() && capability.is_some() {
            return Some(Resolved::Conflict(name.to_owned()));
        }
        if let Some(module) = &self.module
            && let Some(tool) = module.get(name)
        {
            return Some(Resolved::Module(module, tool));
        }
        if let Some(mcp) = &self.mcp
            && let Some(tool) = mcp.get(name)
        {
            return Some(Resolved::Mcp(mcp, tool));
        }
        if let Some((host, tool)) = builtin {
            return Some(Resolved::Builtin(host, tool));
        }
        capability.map(Resolved::Capability)
    }

    fn covered(&self, name: &str) -> bool {
        self.builtin
            .as_ref()
            .is_some_and(|host| host.get(name).is_some())
            || self
                .mcp
                .as_ref()
                .is_some_and(|host| host.get(name).is_some())
            || self
                .module
                .as_ref()
                .is_some_and(|host| host.get(name).is_some())
    }

    /// 根节点未指定路由时的入口名称, 优先 LLM 适配器
    pub(crate) fn pick_route(&self) -> Option<String> {
        let mut fallback = None;
        for (name, capability) in &self.capabilities {
            if self.covered(name) {
                continue;
            }
            if matches!(adapter_of(capability.model.adapter), Adapter::Chat(_)) {
                return Some(name.clone());
            }
            fallback.get_or_insert_with(|| name.clone());
        }
        fallback
    }

    pub(crate) async fn call(&self, name: &str, params: Value) -> Result<Value> {
        match self.resolve(name) {
            Some(Resolved::Builtin(host, _)) => host.call(name, params).await,
            Some(Resolved::Module(host, _)) => host.call(name, params).await,
            Some(Resolved::Mcp(host, _)) => host.call(name, params).await,
            Some(Resolved::Capability(_)) => Err(CoreError::Internal(
                "capability cannot execute a JSON tool call".into(),
            )),
            Some(Resolved::Conflict(name)) => Err(conflict(&name)),
            None => Err(CoreError::Denied(format!("unknown tool: {name}"))),
        }
    }

    pub(crate) fn build(self: &Arc<Self>, node: &mut Node) -> Result<Box<dyn Task>> {
        if node.task_pending.is_empty() {
            return Err(CoreError::Denied("input content is empty".into()));
        }
        if node.route.is_none() {
            if node.parent.is_some() {
                return Err(CoreError::Denied(format!("node {} has no route", node.id)));
            }
            node.route = Some(self.pick_route().ok_or_else(|| {
                CoreError::Denied("no capability can serve the root node".into())
            })?);
        }
        let name = node
            .route
            .as_deref()
            .ok_or_else(|| CoreError::Denied(format!("node {} has no route", node.id)))?;
        let resolved = self
            .resolve(name)
            .ok_or_else(|| CoreError::Denied(format!("unknown route: {name}")))?;
        resolved.check()?;
        match resolved {
            Resolved::Capability(capability) => {
                if stored_request(&node.task_pending).is_some() {
                    return Err(CoreError::Denied(format!(
                        "stored tool request cannot launch capability {name}"
                    )));
                }
                let contexts = node
                    .contexts
                    .iter()
                    .chain(&node.task_pending)
                    .cloned()
                    .collect();
                match adapter_of(capability.model.adapter) {
                    Adapter::Chat(chat) => Ok(Box::new(LlmJob::new(
                        chat,
                        contexts,
                        capability.model.clone(),
                        Arc::clone(self),
                    ))),
                    Adapter::Ocr(ocr) => Ok(Box::new(DsOcrJob::new(
                        ocr,
                        node.task_pending
                            .iter()
                            .flat_map(|message| &message.content)
                            .cloned()
                            .collect(),
                        capability.model.clone(),
                    ))),
                }
            }
            Resolved::Builtin(_, tool) | Resolved::Module(_, tool) | Resolved::Mcp(_, tool) => {
                let task_id = node
                    .task_id
                    .as_deref()
                    .ok_or_else(|| CoreError::Denied(format!("missing tool call ID for {name}")))?;
                let (call_name, params) = stored_call(&node.task_pending)?;
                if call_name != name {
                    return Err(CoreError::Denied(format!(
                        "stored tool {call_name} does not match route {name}"
                    )));
                }
                tool.validate(&params)?;
                Ok(Box::new(ToolCallJob::new(
                    task_id.to_owned(),
                    name.to_owned(),
                    params,
                    Arc::clone(self),
                )))
            }
            Resolved::Conflict(name) => Err(conflict(&name)),
        }
    }
}

pub(crate) enum Resolved<'a> {
    Capability(&'a Capability),
    Builtin(&'a BuiltinHost, &'a Tool),
    Module(&'a Arc<dyn ModHost>, &'a Tool),
    Mcp(&'a Arc<dyn ToolHost>, &'a Tool),
    /// builtin 与 capability 重名
    Conflict(String),
}

impl<'a> Resolved<'a> {
    pub(crate) fn tool(&self) -> Option<&'a Tool> {
        match *self {
            Self::Capability(_) | Self::Conflict(_) => None,
            Self::Builtin(_, tool) | Self::Module(_, tool) | Self::Mcp(_, tool) => Some(tool),
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        match self {
            Self::Capability(_) => Ok(()),
            Self::Conflict(name) => Err(conflict(name)),
            Self::Builtin(_, tool) | Self::Module(_, tool) | Self::Mcp(_, tool) => tool.check(),
        }
    }
}

fn conflict(name: &str) -> CoreError {
    CoreError::Denied(format!("builtin and capability both declare tool {name}"))
}
