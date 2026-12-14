use super::Result;
use super::prompt::Resources;
use super::tools;
use agent::context::{Contexts, ModelId};
use agent::handler::{PreparedPrompt, TaskSource};
use agent::router::Router;
use agent::tools::ToolId;
use mcp::RegistryHandle;
use module::{ModInfo, View};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, RwLock};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelInfo {
    #[serde(flatten)]
    pub id: ModelId,
    pub description: String,
    pub available: bool,
    pub unavailable_reason: Option<&'static str>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ResourceState {
    pub revision: u64,
    pub enabled_mods: BTreeSet<String>,
    pub effective_mods: BTreeSet<String>,
    pub missing_mods: BTreeSet<String>,
    pub mods: Vec<ModInfo>,
    pub models: Vec<ModelInfo>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Changes<T, K> {
    pub added: Vec<T>,
    pub modified: Vec<T>,
    pub removed: Vec<K>,
}

impl<T: Clone, K: Ord + Clone> Changes<T, K> {
    fn between(
        previous: &[T],
        next: &[T],
        key: impl Fn(&T) -> &K,
        same: impl Fn(&T, &T) -> bool,
    ) -> Self {
        fn index<'a, T, K: Ord>(items: &'a [T], key: &impl Fn(&T) -> &K) -> BTreeMap<&'a K, &'a T> {
            items.iter().map(|v| (key(v), v)).collect()
        }
        let mut old = index(previous, &key);
        let mut added = vec![];
        let mut modified = vec![];
        for value in next {
            match old.remove(key(value)) {
                None => added.push(value.clone()),
                Some(prior) if !same(&prior, value) => modified.push(value.clone()),
                _ => (),
            }
        }
        Self {
            added,
            modified,
            removed: old.into_keys().into_iter().map(|k| k.to_owned()).collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ResourceChanges {
    pub enabled_mods: BTreeSet<String>,
    pub effective_mods: BTreeSet<String>,
    pub missing_mods: BTreeSet<String>,
    pub mods: Changes<ModInfo, String>,
    pub models: Changes<ModelInfo, ModelId>,
}

#[derive(Default)]
pub struct Modified {
    pub mods: BTreeSet<String>,
    pub models: BTreeSet<ModelId>,
}

impl ResourceState {
    pub fn changes(&self, old: &Self, modified: &Modified) -> ResourceChanges {
        ResourceChanges {
            enabled_mods: self.enabled_mods.clone(),
            effective_mods: self.effective_mods.clone(),
            missing_mods: self.missing_mods.clone(),
            mods: Changes::between(
                &old.mods,
                &self.mods,
                |m| &m.name,
                |a, b| a == b && !modified.mods.contains(&a.name),
            ),
            models: Changes::between(
                &old.models,
                &self.models,
                |m| &m.id,
                |a, b| a == b && !modified.models.contains(&a.id),
            ),
        }
    }
}

pub struct Catalog {
    resources: Resources,
    pub view: Arc<View>,
    pub state: ResourceState,
}

impl Catalog {
    pub fn new(view: Arc<View>, previous: Option<&Self>) -> Self {
        let mut state = ResourceState {
            revision: view.revision,
            ..Default::default()
        };
        for (source, m) in view.modules() {
            state.enabled_mods.insert(source.to_owned());
            state.mods.push(m.info());
            for model in &m.models {
                let id = ModelId {
                    source: source.to_owned(),
                    name: model.name.clone(),
                };
                let reason = if model.api_key.is_empty() {
                    Some("missing_key")
                } else if !ToolId::model(source, &model.name).valid() {
                    Some("invalid_address")
                } else {
                    None
                };
                state.models.push(ModelInfo {
                    id,
                    description: model.description.clone(),
                    available: reason.is_none(),
                    unavailable_reason: reason,
                });
            }
        }
        state.effective_mods = state.enabled_mods.clone();
        let resources = Resources::new(
            &view,
            previous.map(|old| (old.view.as_ref(), &old.resources)),
        );
        Self {
            view,
            state,
            resources,
        }
    }

    pub fn changed(&self, previous: &Self) -> Modified {
        let mut modified = Modified::default();
        for source in self.state.enabled_mods.union(&previous.state.enabled_mods) {
            if let (Some(next), Some(old)) = (self.view.get(source), previous.view.get(source)) {
                if next.same_resources(old) {
                    continue;
                }
                // API keys and rules can change without affecting the public model fields
                let prior: BTreeMap<_, _> = old.models.iter().map(|m| (&m.name, m)).collect();
                for model in &next.models {
                    if prior.get(&model.name).is_some_and(|old| *old != model) {
                        modified.models.insert(ModelId {
                            source: source.clone(),
                            name: model.name.clone(),
                        });
                    }
                }
            }
            modified.mods.insert(source.clone());
        }
        modified
    }
}

#[derive(Clone, Default)]
pub struct Reader(Arc<RwLock<Arc<View>>>);

impl Reader {
    pub fn snapshot(&self) -> Arc<View> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct Source {
    hosts: Router,
    reader: Reader,
    cache: RwLock<Arc<Cache>>,
}

pub struct Cache {
    pub view: Arc<View>,
    pub state: ResourceState,
    resources: Resources,
    router: Arc<Router>,
    cwd: Arc<str>,
}

impl Cache {
    pub fn prepare(&self, history: &Contexts) -> Option<PreparedPrompt> {
        self.resources.prepare(&self.view, history, &self.cwd)
    }

    fn new(
        hosts: &Router,
        catalog: &Catalog,
        enabled: &BTreeSet<String>,
        cwd: Arc<str>,
        revision: u64,
    ) -> Self {
        let view = Arc::new(catalog.view.selected(enabled));
        let resources = Resources::new(&view, Some((&catalog.view, &catalog.resources)));
        let effective_mods: BTreeSet<_> = enabled
            .intersection(&catalog.state.enabled_mods)
            .cloned()
            .collect();
        let missing_mods = enabled.difference(&effective_mods).cloned().collect();
        let models: Vec<_> = catalog
            .state
            .models
            .iter()
            .filter(|model| enabled.contains(&model.id.source))
            .cloned()
            .collect();
        let mut router = hosts.clone();
        for (model, info) in view.models().zip(&models) {
            if info.available
                && let Err(error) = router.model(model.clone())
            {
                log::warn!(
                    "cannot register model {}/{}: {error}",
                    model.source,
                    model.name
                );
            }
        }
        let mods = view.modules().map(|(_, m)| m.info()).collect();
        let state = ResourceState {
            revision,
            enabled_mods: enabled.clone(),
            effective_mods,
            missing_mods,
            models,
            mods,
        };
        Self {
            view,
            state,
            resources,
            router: Arc::new(router),
            cwd,
        }
    }
}

impl Source {
    pub fn new(
        catalog: &Catalog,
        enabled: &BTreeSet<String>,
        registry: &RegistryHandle,
        work_directory: &Path,
    ) -> Result<Self> {
        let reader = Reader::default();
        let current = reader.clone();
        let registry = registry.filtered(move |id, config| {
            current
                .snapshot()
                .server(&id.source, &id.name)
                .is_some_and(|server| server.config == *config)
        });
        let mut hosts = Router::with_defaults()?;
        hosts.tool_hosts(tools::hosts(reader.clone(), registry))?;
        let cache = Arc::new(Cache::new(
            &hosts,
            catalog,
            enabled,
            work_directory.to_string_lossy().into(),
            1,
        ));
        *reader.0.write().unwrap_or_else(|e| e.into_inner()) = cache.view.clone();
        Ok(Self {
            hosts,
            reader,
            cache: RwLock::new(cache),
        })
    }

    pub fn current(&self) -> Arc<Cache> {
        self.cache.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn rebuild(&self, catalog: &Catalog, enabled: &BTreeSet<String>) -> Arc<Cache> {
        let previous = self.current();
        Arc::new(Cache::new(
            &self.hosts,
            catalog,
            enabled,
            previous.cwd.clone(),
            previous.state.revision + 1,
        ))
    }

    pub fn publish(&self, next: Arc<Cache>) {
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        *self.reader.0.write().unwrap_or_else(|e| e.into_inner()) = next.view.clone();
        *cache = next;
    }
}

impl TaskSource for Source {
    fn prepare(&self, history: &Contexts) -> Option<PreparedPrompt> {
        self.current().prepare(history)
    }
    fn router(&self) -> Arc<Router> {
        self.current().router.clone()
    }
}
