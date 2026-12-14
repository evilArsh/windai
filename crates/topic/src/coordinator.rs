use super::source::Source;
use super::storage::TopicFile;
use super::{Result, TopicError};
use mcp::{McpOptions, RegistryHandle, ServerId};
use module::{ModuleStore, View};
use std::collections::{BTreeMap, BTreeSet};
use std::ptr;
use std::sync::{Arc, Mutex};
use utils::dirs::AppDirs;

struct OpenTopic {
    file: TopicFile,
    source: Arc<Source>,
}

#[derive(Default)]
struct State {
    topics: BTreeMap<String, OpenTopic>,
    services: BTreeSet<ServerId>,
}

pub(crate) struct Coordinator {
    pub store: ModuleStore,
    pub registry: RegistryHandle,
    state: Mutex<State>,
}

impl Coordinator {
    pub fn open(dirs: AppDirs, options: McpOptions) -> Result<Self> {
        Ok(Self {
            store: ModuleStore::open(dirs)?,
            registry: mcp::init(options),
            state: Mutex::default(),
        })
    }

    pub fn update<T>(
        &self,
        retry_failed: bool,
        change: impl FnOnce(&ModuleStore) -> module::Result<T>,
    ) -> Result<T> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.store.snapshot();
        let result = change(&self.store)?;
        let view = self.store.snapshot();
        for topic in state.topics.values() {
            let enabled = &topic.file.enabled_mods;
            if enabled
                .iter()
                .any(|name| old.get(name).map(ptr::from_ref) != view.get(name).map(ptr::from_ref))
            {
                topic.source.update(view.selected(enabled));
            }
        }
        self.reconcile(&mut state, &view, retry_failed);
        Ok(result)
    }

    pub fn attach(&self, file: TopicFile) -> Result<Arc<Source>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let view = self.store.snapshot();
        let source = Arc::new(Source::new(
            view.selected(&file.enabled_mods),
            &self.registry,
            &file.work_directory,
        )?);
        state.topics.insert(
            file.id.clone(),
            OpenTopic {
                file,
                source: source.clone(),
            },
        );
        self.reconcile(&mut state, &view, false);
        Ok(source)
    }

    pub fn select(&self, id: &str, name: String, enable: bool) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let topic = state.topics.get_mut(id).ok_or(TopicError::Closed)?;
        if topic.file.enabled_mods.contains(&name) == enable {
            return Ok(());
        }
        let view = self.store.snapshot();
        let mut next = topic.file.clone();
        if enable {
            if view.get(&name).is_none() {
                return Err(TopicError::UnknownMod(name));
            }
            next.enabled_mods.insert(name);
        } else {
            next.enabled_mods.remove(&name);
        }
        next.save(self.store.dirs())?;
        topic.source.update(view.selected(&next.enabled_mods));
        topic.file = next;
        self.reconcile(&mut state, &view, false);
        Ok(())
    }

    pub fn detach(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.topics.remove(id);
        self.reconcile(&mut state, &self.store.snapshot(), false);
    }

    fn reconcile(&self, state: &mut State, view: &View, retry_failed: bool) {
        let mut services = BTreeSet::new();
        let enabled: BTreeSet<_> = state
            .topics
            .values()
            .flat_map(|topic| &topic.file.enabled_mods)
            .collect();
        for definition in view.mcp().filter(|def| enabled.contains(&def.source)) {
            let server = ServerId::new(&definition.source, &definition.name);
            if retry_failed || !self.registry.matches(&server, &definition.config) {
                self.registry.acquire(definition.clone());
            }
            services.insert(server);
        }
        for id in state.services.difference(&services) {
            self.registry.release(&id.source, &id.name);
        }
        state.services = services;
    }
}
