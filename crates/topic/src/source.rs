use super::prompt::Resources;
use super::storage::TopicFile;
use super::tools;
use super::{Result, TopicEvent};
use agent::context::{Contexts, ModelId};
use agent::handler::{PreparedPrompt, TaskSource};
use agent::router::Router;
use agent::tools::ToolId;
use mcp::{BUILTIN_SOURCE, McpEvent, RegistryHandle};
use module::View;
use serde::Serialize;
use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;

#[derive(Debug, Serialize)]
pub struct TopicSnapshot {
    pub enabled_mods: BTreeSet<String>,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Serialize)]
pub struct ModelInfo {
    #[serde(flatten)]
    pub id: ModelId,
    pub description: String,
    /// Whether the user has enabled this model in the topic.
    pub enabled: bool,
    /// Whether the model configuration permits a request, independent of the checkbox.
    pub available: bool,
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
    cwd: String,
    cache: RwLock<Arc<Cache>>,
}

struct Cache {
    view: Arc<View>,
    resources: Option<Resources>,
    router: Arc<Router>,
}

impl Cache {
    fn new(
        hosts: &Router,
        view: Arc<View>,
        cwd: &str,
        disabled: &BTreeSet<ModelId>,
        previous: Option<&Self>,
    ) -> Self {
        let resources = Resources::new(
            &view,
            cwd,
            previous.and_then(|old| Some((old.view.as_ref(), old.resources.as_ref()?))),
        );
        let mut router = hosts.clone();
        for model in view.models() {
            if model.api_key.is_empty() || disabled.contains(&ModelId::from(model)) {
                continue;
            }
            if let Err(error) = router.model(model.clone()) {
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
        }
    }
}

impl Source {
    pub fn new(view: View, registry: &RegistryHandle, file: &TopicFile) -> Result<Self> {
        let view = Arc::new(view);
        let reader = Reader(Arc::new(RwLock::new(view.clone())));
        let current = reader.clone();
        let registry = registry.filtered(move |id, config| {
            current
                .snapshot()
                .server(&id.source, &id.name)
                .is_some_and(|server| server.config == *config)
        });
        let mut hosts = Router::with_defaults()?;
        hosts.tool_hosts(tools::hosts(reader.clone(), registry))?;
        let cwd = file.work_directory.to_string_lossy().into_owned();
        let cache = RwLock::new(Arc::new(Cache::new(
            &hosts,
            view,
            &cwd,
            &file.disabled_models,
            None,
        )));
        Ok(Self {
            events: broadcast::channel(256).0,
            hosts,
            reader,
            cwd,
            cache,
        })
    }

    pub fn snapshot(&self, file: &TopicFile) -> TopicSnapshot {
        let models = self
            .reader
            .snapshot()
            .models()
            .map(|model| {
                let id = ModelId::from(model);
                ModelInfo {
                    enabled: !file.disabled_models.contains(&id),
                    available: !model.api_key.is_empty()
                        && ToolId::model(&id.source, &id.name).valid(),
                    description: model.description.clone(),
                    id,
                }
            })
            .collect();
        TopicSnapshot {
            enabled_mods: file.enabled_mods.clone(),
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

    pub fn update(&self, view: View, disabled: &BTreeSet<ModelId>) {
        let view = Arc::new(view);
        let previous = self.current();
        let next = Arc::new(Cache::new(
            &self.hosts,
            view.clone(),
            &self.cwd,
            disabled,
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

    fn router(&self) -> Arc<Router> {
        self.current().router.clone()
    }
}
