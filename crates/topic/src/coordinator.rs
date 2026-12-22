use super::allocator::RouterFactory;
use super::source::{Source, TopicSnapshot};
use super::storage::TopicFile;
use super::{Modules, Result, RuntimeInfo, TopicError, TopicHandle};
use agent::context::ModelId;
use mcp::{McpOptions, RegistryHandle, ServerId};
use module::{ModuleSnapshot, ModuleStore, ResourceRegistry};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use utils::dirs::AppDirs;
use utils::name::is_name;

pub(crate) enum TopicChange {
    SetModEnabled { name: String, enabled: bool },
    SetModelEnabled { id: ModelId, enabled: bool },
    SetModels(BTreeSet<ModelId>),
    UpdateConfig(Map<String, Value>),
}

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
    router_factory: RouterFactory,
    state: Mutex<State>,
    pub changes: watch::Sender<u64>,
}

impl Coordinator {
    pub fn new(
        dirs: AppDirs,
        options: McpOptions,
        resource_registry: ResourceRegistry,
        router_factory: RouterFactory,
    ) -> Result<Self> {
        Ok(Self {
            router_factory,
            store: ModuleStore::open(dirs, resource_registry)?,
            registry: mcp::init(options),
            state: Mutex::default(),
            changes: watch::Sender::new(0),
        })
    }

    pub fn update<T>(&self, change: impl FnOnce(&ModuleStore) -> module::Result<T>) -> Result<T> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.store.snapshot();
        let result = change(&self.store)?;
        let view = self.store.snapshot();
        let changed = view.changed_modules(&old);
        for topic in state.topics.values() {
            let enabled = &topic.file.enabled_mods;
            if !enabled.is_disjoint(&changed) {
                topic
                    .source
                    .update(view.active(enabled), &topic.file, &changed);
            }
        }
        self.reconcile(&mut state, &view);
        if !changed.is_empty() || old.diagnostics() != view.diagnostics() {
            self.changes
                .send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        Ok(result)
    }

    pub fn attach(
        self: &Arc<Self>,
        file: TopicFile,
        handle: &Arc<TopicHandle>,
    ) -> Result<Arc<Source>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // An interrupted open may still be completing on a blocking thread.
        if state.topics.contains_key(&file.id) {
            return Err(TopicError::AlreadyOpen(file.id));
        }
        let view = self.store.snapshot();
        let visible = view.active(&file.enabled_mods);
        let info = RuntimeInfo::new(self.store.dirs(), &file);
        let modules = Modules::new(self);
        let source = Arc::new(Source::new(
            visible,
            modules,
            &self.registry,
            &file,
            handle,
            info,
            &self.router_factory,
        )?);
        state.topics.insert(
            file.id.clone(),
            OpenTopic {
                file,
                source: source.clone(),
            },
        );
        self.reconcile(&mut state, &view);
        Ok(source)
    }

    pub fn snapshot(&self, id: &str) -> Result<TopicSnapshot> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let topic = state.topics.get(id).ok_or(TopicError::Closed)?;
        Ok(topic
            .source
            .snapshot(&topic.file, self.store.list(), self.store.diagnostics()))
    }

    pub async fn update_topic(self: &Arc<Self>, id: &str, change: TopicChange) -> Result<()> {
        let resources = self.clone();
        let id = id.to_owned();
        spawn_blocking(move || resources.apply(&id, change)).await?
    }

    fn apply(&self, topic_id: &str, change: TopicChange) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let topic = state.topics.get_mut(topic_id).ok_or(TopicError::Closed)?;
        let view = self.store.snapshot();
        let mut next = topic.file.clone();
        let visible = match change {
            TopicChange::UpdateConfig(config) => {
                next.config.extend(config);
                if next.config == topic.file.config {
                    return Ok(());
                }
                view.active(&next.enabled_mods)
            }
            TopicChange::SetModEnabled { name, enabled } => {
                if !is_name(&name) {
                    return Err(module::Error::InvalidModName.into());
                }
                if next.enabled_mods.contains(&name) == enabled {
                    return Ok(());
                }
                if enabled {
                    if view.module(&name).is_none() {
                        return Err(TopicError::UnknownMod(name));
                    }
                    next.enabled_mods.insert(name);
                } else {
                    next.enabled_mods.remove(&name);
                }
                view.active(&next.enabled_mods)
            }
            TopicChange::SetModelEnabled { id, enabled } => {
                let visible = view.active(&next.enabled_mods);
                if !module_models::iter(&visible).any(|m| ModelId::from(m) == id) {
                    return Err(TopicError::UnknownModel(id));
                }
                let changed = if enabled {
                    next.disabled_models.remove(&id)
                } else {
                    next.disabled_models.insert(id)
                };
                if !changed {
                    return Ok(());
                }
                visible
            }
            TopicChange::SetModels(models) => {
                let visible = view.active(&next.enabled_mods);
                let ids: BTreeSet<_> = module_models::iter(&visible).map(ModelId::from).collect();
                if let Some(id) = models.difference(&ids).next() {
                    return Err(TopicError::UnknownModel(id.clone()));
                }
                // Hidden models keep their previous setting until they reappear.
                next.disabled_models.retain(|id| !ids.contains(id));
                next.disabled_models
                    .extend(ids.difference(&models).cloned());
                if next.disabled_models == topic.file.disabled_models {
                    return Ok(());
                }
                visible
            }
        };
        next.save(self.store.dirs())?;
        let mods_changed = topic.file.enabled_mods != next.enabled_mods;
        topic.source.update(visible, &next, &BTreeSet::new());
        topic.file = next;
        if mods_changed {
            self.reconcile(&mut state, &view);
        }
        Ok(())
    }

    pub fn detach(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.topics.remove(id);
        self.reconcile(&mut state, &self.store.snapshot());
    }

    fn reconcile(&self, state: &mut State, snapshot: &ModuleSnapshot) {
        let mut services = BTreeSet::new();
        let enabled: BTreeSet<_> = state
            .topics
            .values()
            .flat_map(|topic| topic.file.enabled_mods.iter().cloned())
            .collect();
        let active = snapshot.active(&enabled);
        for definition in module_mcp::definitions(&active) {
            services.insert(ServerId::new(&definition.source, &definition.name));
            self.registry.acquire(definition.clone());
        }
        for id in state.services.difference(&services) {
            self.registry.release(&id.source, &id.name);
        }
        state.services = services;
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Coordinator, Modules, TopicChange, TopicError, TopicFile, TopicHandle};
    use mcp::{ServerId, ServiceState};
    use module::{ModFiles, ResourceRegistry};
    use std::fs;
    use tempfile::TempDir;
    use utils::dirs::AppDirs;

    #[test]
    fn retried_attach_cannot_replace_a_topic_awaiting_detach() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path());
        let file = TopicFile::create(&dirs, "work".into(), tmp.path(), Default::default()).unwrap();
        let resources = Arc::new(
            Coordinator::new(
                dirs,
                Default::default(),
                module_builtin::registry(),
                Arc::new(|_| Ok(Default::default())),
            )
            .unwrap(),
        );
        let (handle, _commands) = TopicHandle::channel(file.id.clone(), Default::default());
        let first = resources.attach(file.clone(), &handle).unwrap();
        assert!(matches!(
            resources.attach(file.clone(), &handle),
            Err(TopicError::AlreadyOpen(_))
        ));
        resources.detach("work");
        drop(first);
        assert!(resources.attach(file, &handle).is_ok());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mcp_services_follow_the_active_mod_view() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path());
        let mod_root = tmp.path().join("mods/demo/mcp");
        fs::create_dir_all(&mod_root).unwrap();
        fs::write(
            mod_root.parent().unwrap().join("mod.json"),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        )
        .unwrap();
        fs::write(
            mod_root.join("servers.json"),
            r#"{"remote":{"command":"windai-command-that-does-not-exist"}}"#,
        )
        .unwrap();
        let mut registry = ResourceRegistry::new();
        registry.register(module_mcp::provider()).unwrap();
        let resources = Arc::new(
            Coordinator::new(
                dirs.clone(),
                Default::default(),
                registry,
                Arc::new(|_| Ok(Default::default())),
            )
            .unwrap(),
        );
        let file = TopicFile::create(&dirs, "work".into(), tmp.path(), ["demo".to_owned()].into())
            .unwrap();
        let (handle, _commands) = TopicHandle::channel(file.id.clone(), Default::default());
        let source = resources.attach(file, &handle).unwrap();
        let server = ServerId::new("demo", "remote");
        assert!(resources.state.lock().unwrap().services.contains(&server));
        assert!(
            source
                .runtime
                .services()
                .iter()
                .any(|event| event.source == server.source && event.server == server.name)
        );
        resources
            .update_topic(
                "work",
                TopicChange::SetModEnabled {
                    name: "demo".into(),
                    enabled: false,
                },
            )
            .await
            .unwrap();
        assert!(resources.state.lock().unwrap().services.is_empty());
        assert!(
            resources
                .registry
                .services()
                .iter()
                .all(|event| event.source != "demo")
        );
        resources.detach("work");
        resources.registry.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rescan_and_unrelated_install_retry_a_failed_active_service() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path());
        let mod_root = tmp.path().join("mods/demo/mcp");
        fs::create_dir_all(&mod_root).unwrap();
        fs::write(
            mod_root.parent().unwrap().join("mod.json"),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        )
        .unwrap();
        fs::write(
            mod_root.join("servers.json"),
            r#"{"bad":{"command":"windai-command-that-does-not-exist"}}"#,
        )
        .unwrap();
        let mut registry = ResourceRegistry::new();
        registry.register(module_mcp::provider()).unwrap();
        let resources = Arc::new(
            Coordinator::new(
                dirs.clone(),
                Default::default(),
                registry,
                Arc::new(|_| Ok(Default::default())),
            )
            .unwrap(),
        );
        let file = TopicFile::create(&dirs, "work".into(), tmp.path(), ["demo".to_owned()].into())
            .unwrap();
        let (handle, _commands) = TopicHandle::channel(file.id.clone(), Default::default());
        let modules = Modules::new(&resources);
        let mut events = resources.registry.subscribe();
        let mut expect_failed_attempt = async || {
            for state in [
                ServiceState::Starting,
                ServiceState::Failed { stage: "start" },
            ] {
                let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
                    .await
                    .expect("expected MCP service event")
                    .unwrap();
                assert_eq!(event.source, "demo");
                assert_eq!(event.server, "bad");
                assert_eq!(event.state, state);
            }
        };

        resources.attach(file, &handle).unwrap();
        expect_failed_attempt().await;
        modules.rescan().await.unwrap();
        expect_failed_attempt().await;
        modules
            .install(ModFiles {
                name: "other".into(),
                files: [(
                    module::MOD_MANIFEST.into(),
                    r#"{"name":"other","version":"1","default_enabled":false}"#.into(),
                )]
                .into(),
                revision: None,
            })
            .await
            .unwrap();
        expect_failed_attempt().await;
        resources.detach("work");
        resources.registry.shutdown().await;
    }
}
