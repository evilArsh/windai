use super::Result;
use super::prompt::Resources;
use super::tools;
use agent::context::Contexts;
use agent::handler::{PreparedPrompt, TaskSource};
use agent::router::Router;
use mcp::RegistryHandle;
use module::View;
use std::path::Path;
use std::sync::{Arc, RwLock};

#[derive(Clone)]
pub struct Reader(Arc<RwLock<Arc<View>>>);

impl Reader {
    pub fn snapshot(&self) -> Arc<View> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct Source {
    hosts: Router,
    reader: Reader,
    cwd: String,
    cache: RwLock<Cache>,
}

struct Cache {
    view: Arc<View>,
    resources: Resources,
    router: Arc<Router>,
}

impl Cache {
    fn new(hosts: &Router, view: Arc<View>, previous: Option<&Self>) -> Self {
        let resources = Resources::new(
            &view,
            previous.map(|old| (old.view.as_ref(), &old.resources)),
        );
        let mut router = hosts.clone();
        for model in view.models().filter(|model| !model.api_key.is_empty()) {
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
    pub fn new(view: View, registry: &RegistryHandle, work_directory: &Path) -> Result<Self> {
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
        let cache = RwLock::new(Cache::new(&hosts, view, None));
        Ok(Self {
            hosts,
            reader,
            cwd: work_directory.to_string_lossy().into_owned(),
            cache,
        })
    }

    pub fn update(&self, view: View) {
        let view = Arc::new(view);
        let next = {
            let previous = self.cache.read().unwrap_or_else(|e| e.into_inner());
            Cache::new(&self.hosts, view.clone(), Some(&previous))
        };
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        *self.reader.0.write().unwrap_or_else(|e| e.into_inner()) = view;
        *cache = next;
    }
}

impl TaskSource for Source {
    fn prepare(&self, history: &Contexts) -> Option<PreparedPrompt> {
        let cache = self.cache.read().unwrap_or_else(|e| e.into_inner());
        cache.resources.prepare(&cache.view, history, &self.cwd)
    }

    fn router(&self) -> Arc<Router> {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .router
            .clone()
    }
}
