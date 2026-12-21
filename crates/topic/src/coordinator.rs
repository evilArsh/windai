use super::allocator::TopicHostFactory;
use super::source::{Source, TopicSnapshot};
use super::storage::TopicFile;
use super::{Modules, Result, RuntimeInfo, TopicError, TopicHandle};
use agent::context::ModelId;
#[cfg(test)]
use agent::router::Router;
use mcp::{McpOptions, RegistryHandle, ServerId};
use module::{ModId, ModuleSnapshot, ModuleStore, ResourceRegistry};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use utils::dirs::AppDirs;

pub(crate) enum Selection {
    Mod(String, bool),
    Models(BTreeSet<ModelId>),
    Model(ModelId, bool),
    Config(Map<String, Value>),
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
    topic_host_factory: TopicHostFactory,
    state: Mutex<State>,
    pub changes: watch::Sender<u64>,
}

impl Coordinator {
    #[cfg(test)]
    pub fn open_with_registry(
        dirs: AppDirs,
        options: McpOptions,
        resource_registry: ResourceRegistry,
        hosts: Router,
    ) -> Result<Self> {
        Self::new(
            dirs,
            options,
            resource_registry,
            Arc::new(move |_| Ok(hosts.clone())),
        )
    }

    pub fn new(
        dirs: AppDirs,
        options: McpOptions,
        resource_registry: ResourceRegistry,
        topic_host_factory: TopicHostFactory,
    ) -> Result<Self> {
        Ok(Self {
            topic_host_factory,
            store: ModuleStore::open(dirs, resource_registry)?,
            registry: mcp::init(options),
            state: Mutex::default(),
            changes: watch::Sender::new(0),
        })
    }

    pub fn update<T>(
        &self,
        retry_failed: bool,
        change: impl FnOnce(&ModuleStore) -> module::Result<T>,
    ) -> Result<T> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.store.snapshot();
        let diagnostics = self.store.diagnostics();
        let result = change(&self.store)?;
        let view = self.store.snapshot();
        for topic in state.topics.values() {
            let enabled = mod_ids(&topic.file.enabled_mods);
            if selected_changed(&old, &view, &enabled) {
                topic.source.update(view.active(&enabled), &topic.file);
            }
        }
        self.reconcile(&mut state, &view, retry_failed);
        if diagnostics != self.store.diagnostics() || snapshots_changed(&old, &view) {
            self.changes
                .send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        Ok(result)
    }

    pub fn attach(self: &Arc<Self>, file: TopicFile, handle: &TopicHandle) -> Result<Arc<Source>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // An interrupted open may still be completing on a blocking thread.
        if state.topics.contains_key(&file.id) {
            return Err(TopicError::AlreadyOpen(file.id));
        }
        let view = self.store.snapshot();
        let enabled = mod_ids(&file.enabled_mods);
        let visible = view.active(&enabled);
        let info = RuntimeInfo::new(self.store.dirs(), &file);
        let modules = Modules::new(self);
        let source = Arc::new(Source::new(
            visible,
            modules,
            &self.registry,
            &file,
            handle,
            info,
            &self.topic_host_factory,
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

    pub fn snapshot(&self, id: &str) -> Result<TopicSnapshot> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let topic = state.topics.get(id).ok_or(TopicError::Closed)?;
        Ok(topic
            .source
            .snapshot(&topic.file, self.store.list(), self.store.diagnostics()))
    }

    pub async fn select(self: &Arc<Self>, id: &str, selection: Selection) -> Result<()> {
        let resources = self.clone();
        let id = id.to_owned();
        spawn_blocking(move || resources.apply(&id, selection)).await?
    }

    fn apply(&self, id: &str, selection: Selection) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let topic = state.topics.get_mut(id).ok_or(TopicError::Closed)?;
        let view = self.store.snapshot();
        let mut next = topic.file.clone();
        let visible = match selection {
            Selection::Config(config) => {
                next.config.extend(config);
                if next.config == topic.file.config {
                    return Ok(());
                }
                view.active(&mod_ids(&next.enabled_mods))
            }
            Selection::Mod(name, enable) => {
                if next.enabled_mods.contains(&name) == enable {
                    return Ok(());
                }
                if enable {
                    let id = ModId::new(name.clone())
                        .map_err(|_| TopicError::UnknownMod(name.clone()))?;
                    if view.modules().all(|(candidate, _)| candidate != &id) {
                        return Err(TopicError::UnknownMod(name));
                    }
                    next.enabled_mods.insert(name);
                } else {
                    next.enabled_mods.remove(&name);
                }
                view.active(&mod_ids(&next.enabled_mods))
            }
            Selection::Model(model, enabled) => {
                let visible = view.active(&mod_ids(&next.enabled_mods));
                if !module_models::iter(&visible).any(|m| ModelId::from(m) == model) {
                    return Err(TopicError::UnknownModel(model));
                }
                let changed = if enabled {
                    next.disabled_models.remove(&model)
                } else {
                    next.disabled_models.insert(model)
                };
                if !changed {
                    return Ok(());
                }
                visible
            }
            Selection::Models(models) => {
                let visible = view.active(&mod_ids(&next.enabled_mods));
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
        topic.source.update(visible, &next);
        topic.file = next;
        if mods_changed {
            self.reconcile(&mut state, &view, false);
        }
        Ok(())
    }

    pub fn detach(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.topics.remove(id);
        self.reconcile(&mut state, &self.store.snapshot(), false);
    }

    fn reconcile(&self, state: &mut State, snapshot: &ModuleSnapshot, retry_failed: bool) {
        let mut services = BTreeSet::new();
        let enabled: BTreeSet<_> = state
            .topics
            .values()
            .flat_map(|topic| mod_ids(&topic.file.enabled_mods))
            .collect();
        let active = snapshot.active(&enabled);
        for definition in module_mcp::definitions(&active) {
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

fn mod_ids(names: &BTreeSet<String>) -> BTreeSet<ModId> {
    names
        .iter()
        .filter_map(|name| ModId::new(name.clone()).ok())
        .collect()
}

fn selected_changed(
    old: &ModuleSnapshot,
    next: &ModuleSnapshot,
    selected: &BTreeSet<ModId>,
) -> bool {
    selected.iter().any(|id| {
        let before = old
            .modules()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, module)| module);
        let after = next
            .modules()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, module)| module);
        match (before, after) {
            (Some(before), Some(after)) => module_changed(before, after),
            (None, None) => false,
            _ => true,
        }
    })
}

fn snapshots_changed(old: &ModuleSnapshot, next: &ModuleSnapshot) -> bool {
    old.modules().count() != next.modules().count()
        || old.modules().any(|(id, before)| {
            next.modules()
                .find(|(candidate, _)| *candidate == id)
                .is_none_or(|(_, after)| module_changed(before, after))
        })
}

fn module_changed(old: &module::ModSnapshot, next: &module::ModSnapshot) -> bool {
    if old.info() != next.info() {
        return true;
    }
    let before: Vec<_> = old.resources().collect();
    let after: Vec<_> = next.resources().collect();
    before.len() != after.len()
        || before
            .iter()
            .zip(after)
            .any(|((before_type, before), (after_type, after))| {
                before_type != &after_type
                    || before.status() != after.status()
                    || before.revision() != after.revision()
                    || before.descriptors() != after.descriptors()
                    || before.diagnostics() != after.diagnostics()
            })
}

#[cfg(test)]
mod tests {
    use super::{Arc, Coordinator, Selection, TopicError, TopicFile, TopicHandle};
    use mcp::{McpConfig, ServerId, ServiceState};
    use module::ResourceRegistry;
    use std::fs;
    use tempfile::TempDir;
    use utils::dirs::AppDirs;

    #[test]
    fn retried_attach_cannot_replace_a_topic_awaiting_detach() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path());
        let file = TopicFile::create(&dirs, "work".into(), tmp.path(), Default::default()).unwrap();
        let resources = Arc::new(
            Coordinator::open_with_registry(
                dirs,
                Default::default(),
                module_builtin::registry(),
                Default::default(),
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
            Coordinator::open_with_registry(
                dirs.clone(),
                Default::default(),
                registry,
                Default::default(),
            )
            .unwrap(),
        );
        let file = TopicFile::create(
            &dirs,
            "work".into(),
            tmp.path(),
            ["demo".to_owned()].into_iter().collect(),
        )
        .unwrap();
        let (handle, _commands) = TopicHandle::channel(file.id.clone(), Default::default());
        resources.attach(file, &handle).unwrap();
        let server = ServerId::new("demo", "remote");
        let config = McpConfig::Stdio {
            command: "windai-command-that-does-not-exist".into(),
            args: Vec::new(),
            env: Default::default(),
            cwd: mod_root.parent().unwrap().to_path_buf(),
        };
        assert!(resources.registry.matches(&server, &config));
        assert!(
            resources
                .state
                .lock()
                .unwrap()
                .services
                .contains(&ServerId::new("demo", "remote"))
        );
        resources
            .select("work", Selection::Mod("demo".into(), false))
            .await
            .unwrap();
        assert!(resources.state.lock().unwrap().services.is_empty());
        assert!(!resources.registry.matches(&server, &config));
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
    async fn mcp_retry_restarts_a_failed_service_for_an_active_mod() {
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
            Coordinator::open_with_registry(
                dirs.clone(),
                Default::default(),
                registry,
                Default::default(),
            )
            .unwrap(),
        );
        let file = TopicFile::create(
            &dirs,
            "work".into(),
            tmp.path(),
            ["demo".to_owned()].into_iter().collect(),
        )
        .unwrap();
        let (handle, _commands) = TopicHandle::channel(file.id.clone(), Default::default());
        resources.attach(file, &handle).unwrap();

        let server = ServerId::new("demo", "bad");
        let mut failed = false;
        for _ in 0..100 {
            if resources.registry.services().iter().any(|event| {
                event.source == "demo"
                    && event.server == "bad"
                    && matches!(event.state, ServiceState::Failed { .. })
            }) {
                failed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(failed, "invalid MCP command should reach Failed state");

        let mut events = resources.registry.subscribe();
        resources
            .update(true, |_store| Ok::<(), module::Error>(()))
            .unwrap();
        let mut retried = false;
        for _ in 0..20 {
            if let Ok(Ok(event)) =
                tokio::time::timeout(std::time::Duration::from_millis(50), events.recv()).await
                && event.source == "demo"
                && event.server == "bad"
                && matches!(event.state, ServiceState::Starting)
            {
                retried = true;
                break;
            }
        }
        assert!(retried, "retry_failed should schedule a new MCP start");
        assert!(resources.registry.matches(
            &server,
            &McpConfig::Stdio {
                command: "windai-command-that-does-not-exist".into(),
                args: Vec::new(),
                env: Default::default(),
                cwd: mod_root.parent().unwrap().to_path_buf(),
            }
        ));
        resources.detach("work");
        resources.registry.shutdown().await;
    }
}
