use super::events::{AppEvent, Hub, Publisher, TopicStateView};
use super::source::{Catalog, Modified, Source};
use super::storage::{self, TopicFile};
use super::{Result, TopicError};
use agent::context::Kind;
use agent::log::Log;
use mcp::{McpOptions, RegistryHandle, ServerId};
use module::ModuleStore;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use utils::dirs::AppDirs;

struct OpenTopic {
    file: TopicFile,
    source: Arc<Source>,
}

struct State {
    catalog: Catalog,
    topics: BTreeMap<String, OpenTopic>,
    services: BTreeSet<ServerId>,
}

pub(crate) struct Coordinator {
    pub store: ModuleStore,
    pub registry: RegistryHandle,
    pub events: Publisher,
    state: Mutex<State>,
}

impl Coordinator {
    pub fn open(dirs: AppDirs, options: McpOptions) -> Result<Self> {
        let store = ModuleStore::open(dirs)?;
        let catalog = Catalog::new(store.snapshot(), None);
        let events = Publisher::default();
        events.lock().unwrap().catalog = catalog.state.clone();
        let publisher = Arc::downgrade(&events);
        let registry = mcp::init_observed(options, move |event| {
            if let Some(publisher) = publisher.upgrade() {
                publisher.lock().unwrap().mcp(event);
            }
        });
        let state = Mutex::new(State {
            catalog,
            topics: BTreeMap::new(),
            services: BTreeSet::new(),
        });
        Ok(Self {
            store,
            registry,
            events,
            state,
        })
    }

    pub fn update<T>(
        &self,
        retry_failed: bool,
        change: impl FnOnce(&ModuleStore) -> module::Result<T>,
    ) -> Result<T> {
        let mut state = self.state.lock().unwrap();
        let result = change(&self.store)?;
        let catalog = Catalog::new(self.store.snapshot(), Some(&state.catalog));
        let modified = catalog.changed(&state.catalog);
        let mut pending = Vec::new();
        for (id, topic) in &state.topics {
            if !topic.file.enabled_mods.is_disjoint(&modified.mods) {
                let next = topic.source.rebuild(&catalog, &topic.file.enabled_mods);
                let changes = next.state.changes(&topic.source.current().state, &modified);
                pending.push((id, &topic.source, next, changes));
            }
        }
        let change = (!modified.mods.is_empty())
            .then(|| catalog.state.changes(&state.catalog.state, &modified));
        let mut hub = self.events.lock().unwrap();
        hub.catalog = catalog.state.clone();
        if let Some(change) = change {
            hub.send(AppEvent::Catalog {
                revision: catalog.state.revision,
                change,
            });
        }
        for (id, source, next, changes) in pending {
            hub.resources(id, next.state.clone(), changes);
            source.publish(next);
        }
        state.catalog = catalog;
        self.reconcile(&mut state, &mut hub, None, retry_failed);
        Ok(result)
    }

    pub fn attach(&self, file: TopicFile) -> Result<Arc<Source>> {
        let dirs = self.store.dirs();
        let mut models_used = BTreeSet::new();
        for session in storage::list(&dirs.topic_dir(&file.id))? {
            let path = storage::session_path(dirs, &file.id, &session)?;
            for entry in Log::read(&path) {
                if let Kind::Select { model } = entry.data {
                    models_used.insert(model);
                }
            }
        }
        let mut state = self.state.lock().unwrap();
        let id = file.id.clone();
        if state.topics.contains_key(&id) {
            return Err(TopicError::AlreadyOpen(id));
        }
        let source = Arc::new(Source::new(
            &state.catalog,
            &file.enabled_mods,
            &self.registry,
            &file.work_directory,
        )?);
        let mut view = TopicStateView {
            work_directory: file.work_directory.clone(),
            resources: source.current().state.clone(),
            models_used,
            services: vec![],
            sessions: BTreeMap::new(),
        };
        state.topics.insert(
            id.clone(),
            OpenTopic {
                file,
                source: source.clone(),
            },
        );
        let mut hub = self.events.lock().unwrap();
        self.reconcile(&mut state, &mut hub, Some((&id, &mut view)), false);
        hub.open(&id, view);
        Ok(source)
    }

    pub fn select(&self, id: &str, name: String, enable: bool) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let topic = state.topics.get(id).ok_or(TopicError::Closed)?;
        let mut next = topic.file.clone();
        if next.enabled_mods.contains(&name) == enable {
            return Ok(());
        }
        if enable {
            if state.catalog.view.get(&name).is_none() {
                return Err(TopicError::UnknownMod(name));
            }
            next.enabled_mods.insert(name);
        } else {
            next.enabled_mods.remove(&name);
        }
        next.save(self.store.dirs())?;
        let cache = topic.source.rebuild(&state.catalog, &next.enabled_mods);
        let changes = cache
            .state
            .changes(&topic.source.current().state, &Modified::default());
        let mut hub = self.events.lock().unwrap();
        hub.resources(id, cache.state.clone(), changes);
        topic.source.publish(cache);
        if let Some(topic) = state.topics.get_mut(id) {
            topic.file = next;
        }
        self.reconcile(&mut state, &mut hub, None, false);
        Ok(())
    }

    pub fn detach(&self, id: &str, source: &Arc<Source>) {
        let mut state = self.state.lock().unwrap();
        if !state
            .topics
            .get(id)
            .is_some_and(|topic| Arc::ptr_eq(&topic.source, source))
        {
            return;
        }
        state.topics.remove(id);
        let mut hub = self.events.lock().unwrap();
        hub.close(id);
        self.reconcile(&mut state, &mut hub, None, false);
    }

    /// 按完整引用集合对齐，避免同一批次内在主题之间转移引用时重启连接
    fn reconcile(
        &self,
        state: &mut State,
        hub: &mut Hub,
        mut opening: Option<(&str, &mut TopicStateView)>,
        retry_failed: bool,
    ) {
        let mut services = BTreeSet::new();
        for (id, topic) in &state.topics {
            let mut targets = BTreeSet::new();
            for definition in topic.source.current().view.mcp() {
                let server = ServerId::new(&definition.source, &definition.name);
                if services.insert(server.clone())
                    && (retry_failed || !self.registry.matches(&server, &definition.config))
                    && self.registry.acquire(definition.clone())
                {
                    hub.clear_service(&server);
                }
                targets.insert(server);
            }
            if let Some((new, view)) = opening.as_mut()
                && *new == id
            {
                view.services = hub.bindings(&targets);
            } else {
                hub.bind(id, &targets);
            }
        }
        for id in state.services.difference(&services) {
            self.registry.release(&id.source, &id.name);
        }
        state.services = services;
    }
}
