use super::TopicHandle;
use super::prompt::Resources;
use super::runtime::{Runtime, RuntimeInfo};
use super::storage::TopicFile;
use super::{Modules, RouterFactory};
use super::{Result, TopicEvent};
use agent::context::{Contexts, ModelId};
use agent::handler::{PreparedPrompt, TaskSource};
use agent::router::Router;
use agent::tools::ToolId;
use ai::AdapterType;
use arc_swap::ArcSwap;
use mcp::{BUILTIN_SOURCE, McpEvent, RegistryHandle, ServerId};
use module::{ActiveView, ModPackage, ResourceDescriptor};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock, Weak};
use tokio::sync::broadcast;

#[derive(Debug, Default, Serialize)]
pub struct TopicSnapshot {
    pub id: String,
    pub installed: Vec<ModPackage>,
    pub diagnostics: Vec<module::ResourceDiagnostic>,
    pub work_directory: PathBuf,
    pub enabled_mods: BTreeSet<String>,
    pub config: Map<String, Value>,
    pub mods: Vec<ModPackage>,
    pub resources: Vec<ResourceDescriptor>,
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
pub struct ActiveViewReader(Arc<ArcSwap<ActiveView>>);

impl ActiveViewReader {
    fn new(view: Arc<ActiveView>) -> Self {
        Self(Arc::new(ArcSwap::new(view)))
    }

    pub fn snapshot(&self) -> Arc<ActiveView> {
        self.0.load_full()
    }

    fn replace(&self, view: Arc<ActiveView>) {
        self.0.store(view);
    }
}

pub struct TopicContext {
    pub modules: Modules,
    pub topic: Weak<TopicHandle>,
    pub runtime: Runtime,
}

pub struct Source {
    pub events: broadcast::Sender<TopicEvent>,
    base_router: Router,
    pub runtime: Runtime,
    cache: RwLock<Arc<Cache>>,
}

struct Cache {
    resources: Option<Resources>,
    router: Arc<Router>,
    rejected: BTreeSet<ModelId>,
}

fn unavailable(model: &ai::Model) -> Option<&'static str> {
    if model.api_key.is_empty() {
        Some("missing API key")
    } else if utils::client::endpoint_url(
        &model.base_url,
        model.endpoint.as_deref().unwrap_or_default(),
    )
    .is_err()
    {
        Some("invalid API URL")
    } else {
        None
    }
}

impl Cache {
    fn new(
        base_router: &Router,
        view: &ActiveView,
        runtime: &RuntimeInfo,
        file: &TopicFile,
        previous: Option<(&Resources, &BTreeSet<String>)>,
    ) -> Self {
        let resources = Resources::new(view, runtime, base_router.instructions(), previous);
        let mut router = base_router.clone();
        let mut rejected = BTreeSet::new();
        for model in module_models::iter(view) {
            if unavailable(model).is_some() || file.disabled_models.contains(&ModelId::from(model))
            {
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
            resources,
            router: Arc::new(router),
            rejected,
        }
    }
}

impl Source {
    pub fn new(
        view: ActiveView,
        modules: Modules,
        registry: &RegistryHandle,
        file: &TopicFile,
        handle: &Arc<TopicHandle>,
        info: RuntimeInfo,
        factory: &RouterFactory,
    ) -> Result<Self> {
        let view = Arc::new(view);
        let reader = ActiveViewReader::new(view.clone());
        let current = reader.clone();
        let registry = registry.filtered(move |id, config| {
            module_mcp::server(&current.snapshot(), &ServerId::new(&id.source, &id.name))
                .is_some_and(|server| server.config == *config)
        });
        let runtime = Runtime {
            resources: reader,
            info: Arc::new(info),
            registry,
        };
        let base_router = factory(&TopicContext {
            modules,
            topic: Arc::downgrade(handle),
            runtime: runtime.clone(),
        })?;
        let cache = RwLock::new(Arc::new(Cache::new(
            &base_router,
            &view,
            &runtime.info,
            file,
            None,
        )));
        Ok(Self {
            events: broadcast::channel(256).0,
            base_router,
            runtime,
            cache,
        })
    }

    pub fn snapshot(
        &self,
        file: &TopicFile,
        installed: Vec<ModPackage>,
        diagnostics: Vec<module::ResourceDiagnostic>,
    ) -> TopicSnapshot {
        let cache = self.current();
        let view = self.runtime.resources.snapshot();
        let models = module_models::iter(&view)
            .map(|model| {
                let id = ModelId::from(model);
                let unavailable_reason = unavailable(model).or_else(|| {
                    if !ToolId::model(&id.source, &id.name).valid() {
                        Some("invalid model address")
                    } else if cache.rejected.contains(&id) {
                        Some("invalid model configuration or rule")
                    } else {
                        None
                    }
                });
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
            mods: view
                .modules()
                .map(|(_, loaded)| loaded.package().clone())
                .collect(),
            resources: view.descriptors().cloned().collect(),
            models,
        }
    }

    pub fn forward_mcp(&self, event: McpEvent) {
        let visible = self.runtime.resources.snapshot();
        if event.source == BUILTIN_SOURCE
            || module_mcp::server(&visible, &ServerId::new(&event.source, &event.server)).is_some()
        {
            let _ = self.events.send(TopicEvent::Mcp { event });
        }
    }

    fn current(&self) -> Arc<Cache> {
        self.cache.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn update(&self, view: ActiveView, file: &TopicFile, changed: &BTreeSet<String>) {
        let view = Arc::new(view);
        let next = Arc::new(Cache::new(
            &self.base_router,
            &view,
            &self.runtime.info,
            file,
            self.current().resources.as_ref().map(|old| (old, changed)),
        ));
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        self.runtime.resources.replace(view);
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
