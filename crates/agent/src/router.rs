use super::error::{CoreError, Result};
use super::jobs::{Task, dsocr::DsOcrJob, llm::LlmJob, toolcall::ToolCallJob};
use super::tools::{stored_call, stored_request};
use crate::tree::Node;
pub use entry::{Route, RouteKind, RouteSource};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use wind_ai::{Adapter, Tools, adapter_of};

mod entry;
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct Router {
    default: String,
    /// 路由名 -> 候选列表多来源索引
    entries: BTreeMap<String, Vec<(RouteSource, Arc<Route>)>>,
}

impl Router {
    pub fn new(default: impl Into<String>) -> Self {
        Self {
            default: default.into(),
            entries: BTreeMap::new(),
        }
    }

    /// 覆盖该来源注册的全部路由，空集合表示卸载
    ///
    /// 任一路由校验失败时保持原注册表
    pub fn replace(&mut self, source: RouteSource, routes: Vec<Route>) -> Result<()> {
        if matches!(&source, RouteSource::Mod(name) if name.trim().is_empty()) {
            return Err(CoreError::Denied("empty mod name".into()));
        }
        let mut names = HashSet::new();
        for route in &routes {
            route.check(&source)?;
            if !names.insert(&route.name) {
                return Err(CoreError::RouteNameConflict {
                    name: route.name.clone(),
                });
            }
        }
        let mut updated = self.clone();
        updated.entries.retain(|_, candidates| {
            candidates.retain(|(existing, _)| *existing != source);
            !candidates.is_empty()
        });
        for route in routes {
            updated
                .entries
                .entry(route.name.clone())
                .or_default()
                .push((source.clone(), Arc::new(route)));
        }
        if !updated.get(&self.default).is_some_and(Route::is_capability) {
            return Err(CoreError::Denied(format!(
                "default route {} must be a capability",
                self.default
            )));
        }
        *self = updated;
        Ok(())
    }

    fn active(candidates: &[(RouteSource, Arc<Route>)]) -> Option<&Arc<Route>> {
        candidates
            .iter()
            .max_by_key(|(source, _)| source.priority())
            .map(|(_, route)| route)
    }

    fn resolve(&self, name: &str) -> Option<&Arc<Route>> {
        Self::active(self.entries.get(name)?)
    }

    pub fn get(&self, name: &str) -> Option<&Route> {
        self.resolve(name).map(AsRef::as_ref)
    }

    pub fn tools(&self) -> Vec<Tools> {
        self.entries
            .values()
            .filter_map(|candidates| Self::active(candidates))
            .filter(|route| route.visible)
            .map(|route| route.declaration())
            .collect()
    }

    pub(crate) fn build(self: &Arc<Self>, node: &Node) -> Result<Box<dyn Task>> {
        if node.task_pending.is_empty() {
            return Err(CoreError::Denied("input content is empty".into()));
        }
        let name = node.route.as_deref().unwrap_or(self.default.as_str());
        let route = self
            .resolve(name)
            .ok_or_else(|| CoreError::Denied(format!("unknown route: {name}")))?;
        if let RouteKind::Capability(model) = &route.kind {
            if stored_request(&node.task_pending).is_some() {
                return Err(CoreError::Denied(format!(
                    "stored tool request cannot launch capability {name}"
                )));
            }
            return match adapter_of(model.adapter) {
                Adapter::Chat(chat) => Ok(Box::new(LlmJob::new(
                    chat,
                    node.contexts
                        .iter()
                        .chain(&node.task_pending)
                        .cloned()
                        .collect(),
                    model.clone(),
                    Arc::clone(self),
                ))),
                Adapter::Ocr(ocr) => Ok(Box::new(DsOcrJob::new(
                    ocr,
                    node.task_pending
                        .iter()
                        .flat_map(|message| &message.content)
                        .cloned()
                        .collect(),
                    model.clone(),
                ))),
            };
        }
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
        route.validate_params(&params)?;
        Ok(Box::new(ToolCallJob::new(
            task_id.to_owned(),
            Arc::clone(route),
            params,
        )))
    }
}
