use super::prompt::Resources;
use super::runtime::{Runtime, RuntimeInfo};
use super::storage::TopicFile;
use super::tools;
use super::{Modules, TopicHandle};
use super::{Result, TopicEvent};
use agent::context::{Contexts, ModelId};
use agent::handler::{PreparedPrompt, TaskSource};
use agent::router::Router;
use agent::tools::ToolId;
use ai::AdapterType;
use mcp::{BUILTIN_SOURCE, McpEvent, RegistryHandle};
use module::{Loaded, ModInfo, ResourceInfo, View};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;

#[derive(Debug, Default, Serialize)]
pub struct TopicSnapshot {
    pub id: String,
    pub installed: Vec<ModInfo>,
    pub diagnostics: Vec<module::ModDiagnostic>,
    pub work_directory: PathBuf,
    pub enabled_mods: BTreeSet<String>,
    pub config: Map<String, Value>,
    pub mods: Vec<ModInfo>,
    pub resources: Vec<ResourceInfo>,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Serialize)]
pub struct ModelInfo {
    #[serde(flatten)]
    pub id: ModelId,
    pub provider: String,
    pub description: String,
    pub adapter: AdapterType,
    pub context_window: Option<String>,
    /// Whether the user has enabled this model in the topic.
    pub enabled: bool,
    /// Whether the model configuration permits a request, independent of the checkbox.
    pub available: bool,
    pub unavailable_reason: Option<&'static str>,
}

#[derive(Clone)]
pub struct Reader(Arc<RwLock<Arc<View>>>);

impl Reader {
    pub fn snapshot(&self) -> Arc<View> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct Source {
    pub events: broadcast::Sender<TopicEvent>,
    hosts: Router,
    reader: Reader,
    pub runtime: Runtime,
    cache: RwLock<Arc<Cache>>,
}

struct Cache {
    view: Arc<View>,
    resources: Option<Resources>,
    router: Arc<Router>,
    rejected: BTreeSet<ModelId>,
}

impl Cache {
    fn new(
        hosts: &Router,
        view: Arc<View>,
        runtime: &RuntimeInfo,
        file: &TopicFile,
        previous: Option<&Self>,
    ) -> Self {
        let resources = Resources::new(
            &view,
            runtime,
            previous.and_then(|old| Some((old.view.as_ref(), old.resources.as_ref()?))),
        );
        let mut router = hosts.clone();
        let mut rejected = BTreeSet::new();
        for model in view.models() {
            if model.api_key.is_empty() || file.disabled_models.contains(&ModelId::from(model)) {
                continue;
            }
            let mut configured = model.clone();
            if !file.config.is_empty() {
                configured
                    .config
                    .get_or_insert_default()
                    .extend(file.config.clone());
            }
            if let Err(error) = router.model(configured) {
                rejected.insert(ModelId::from(model));
                log::warn!(
                    "cannot register model {}/{}: {error}",
                    model.source,
                    model.name
                );
            }
        }
        Self {
            view,
            resources,
            router: Arc::new(router),
            rejected,
        }
    }
}

impl Source {
    pub fn new(
        view: View,
        mut hosts: Router,
        registry: &RegistryHandle,
        file: &TopicFile,
        handle: &TopicHandle,
        modules: Modules,
        info: RuntimeInfo,
    ) -> Result<Self> {
        let view = Arc::new(view);
        let reader = Reader(Arc::new(RwLock::new(view.clone())));
        let current = reader.clone();
        let registry = registry.filtered(move |id, config| {
            current
                .snapshot()
                .server(&id.source, &id.name)
                .is_some_and(|server| server.config == *config)
        });
        let runtime = Runtime {
            info: Arc::new(info),
            registry,
        };
        hosts.tool_hosts(tools::hosts(
            reader.clone(),
            runtime.clone(),
            handle,
            modules,
        ))?;
        let cache = RwLock::new(Arc::new(Cache::new(
            &hosts,
            view,
            &runtime.info,
            file,
            None,
        )));
        Ok(Self {
            events: broadcast::channel(256).0,
            hosts,
            reader,
            runtime,
            cache,
        })
    }

    pub fn snapshot(
        &self,
        file: &TopicFile,
        installed: Vec<ModInfo>,
        diagnostics: Vec<module::ModDiagnostic>,
    ) -> TopicSnapshot {
        let cache = self.current();
        let view = &cache.view;
        let models = view
            .models()
            .map(|model| {
                let id = ModelId::from(model);
                let unavailable_reason = if model.api_key.is_empty() {
                    Some("missing API key")
                } else if !ToolId::model(&id.source, &id.name).valid() {
                    Some("invalid model address")
                } else if cache.rejected.contains(&id) {
                    Some("invalid model configuration or rule")
                } else {
                    None
                };
                ModelInfo {
                    enabled: !file.disabled_models.contains(&id),
                    available: unavailable_reason.is_none(),
                    unavailable_reason,
                    provider: model.provider.clone(),
                    description: model.description.clone(),
                    adapter: model.adapter,
                    context_window: model.context_window.clone(),
                    id,
                }
            })
            .collect();
        TopicSnapshot {
            id: file.id.clone(),
            installed,
            diagnostics,
            work_directory: file.work_directory.clone(),
            enabled_mods: file.enabled_mods.clone(),
            config: file.config.clone(),
            mods: view.modules().map(|(_, loaded)| loaded.info()).collect(),
            resources: view
                .modules()
                .flat_map(|(_, m)| Loaded::resources(m))
                .collect(),
            models,
        }
    }

    pub fn forward_mcp(&self, event: McpEvent) {
        if event.source == BUILTIN_SOURCE
            || self
                .reader
                .snapshot()
                .server(&event.source, &event.server)
                .is_some()
        {
            let _ = self.events.send(TopicEvent::Mcp { event });
        }
    }

    fn current(&self) -> Arc<Cache> {
        self.cache.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn update(&self, view: View, file: &TopicFile) {
        let view = Arc::new(view);
        let previous = self.current();
        let next = Arc::new(Cache::new(
            &self.hosts,
            view.clone(),
            &self.runtime.info,
            file,
            Some(&previous),
        ));
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        *self.reader.0.write().unwrap_or_else(|e| e.into_inner()) = view;
        *cache = next;
        drop(cache);
        let _ = self.events.send(TopicEvent::ResourcesChanged);
    }
}

impl TaskSource for Source {
    fn prepare(&self, history: &Contexts) -> Option<PreparedPrompt> {
        self.current().resources.as_ref()?.prepare(history)
    }

    fn router(self: Arc<Self>) -> Arc<Router> {
        self.current().router.clone()
    }
}
