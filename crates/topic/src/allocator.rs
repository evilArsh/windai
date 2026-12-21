use super::TopicContext;
use super::coordinator::Coordinator;
use super::storage::TopicFile;
use super::topic::Topic;
use super::{Modules, Result, TopicError, TopicHandle};
use agent::router::Router;
use mcp::McpOptions;
use module::{ModId, ModInfo, ModuleStore, ResourceRegistry};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio_util::sync::CancellationToken;
use tools::ToolHost;
use utils::dirs::AppDirs;

pub struct Allocator {
    resources: Arc<Coordinator>,
    cancel: CancellationToken,
    topics: BTreeMap<String, (TopicHandle, JoinHandle<()>)>,
}

pub type TopicHostFactory = Arc<dyn Fn(&TopicContext) -> Result<Router> + Send + Sync>;

impl Allocator {
    pub fn open(dirs: AppDirs, options: McpOptions) -> Result<Self> {
        Self::open_with_registry(dirs, options, module_builtin::registry(), [])
    }

    pub fn open_with_registry(
        dirs: AppDirs,
        options: McpOptions,
        resource_registry: ResourceRegistry,
        hosts: impl IntoIterator<Item = Arc<dyn ToolHost>>,
    ) -> Result<Self> {
        let mut router = Router::new();
        router.tool_hosts(hosts)?;
        Self::open_with_factory(
            dirs,
            options,
            resource_registry,
            Arc::new(move |_| Ok(router.clone())),
        )
    }

    /// Each Topic builds one router shared by its sessions
    pub fn open_with_factory(
        dirs: AppDirs,
        options: McpOptions,
        resource_registry: ResourceRegistry,
        topic_host_factory: TopicHostFactory,
    ) -> Result<Self> {
        Ok(Self {
            resources: Arc::new(Coordinator::new(
                dirs,
                options,
                resource_registry,
                topic_host_factory,
            )?),
            cancel: CancellationToken::new(),
            topics: BTreeMap::new(),
        })
    }

    pub fn modules(&self) -> Modules {
        Modules::new(&self.resources)
    }

    pub fn subscribe_catalog(&self) -> watch::Receiver<u64> {
        self.resources.changes.subscribe()
    }

    pub fn list(&self) -> Vec<ModInfo> {
        self.resources.store.list()
    }

    async fn update<T: Send + 'static>(
        &mut self,
        retry_failed: bool,
        change: impl FnOnce(&ModuleStore) -> module::Result<T> + Send + 'static,
    ) -> Result<T> {
        self.modules().change(retry_failed, change).await
    }

    pub async fn load(&mut self, path: impl AsRef<Path>) -> Result<ModInfo> {
        let path = path.as_ref().to_owned();
        self.update(false, move |store| store.load(path)).await
    }

    pub async fn unload(&mut self, name: &str) -> Result<()> {
        let id = ModId::new(name.to_owned()).map_err(TopicError::from)?;
        self.update(false, move |store| store.unload(&id)).await
    }

    pub async fn rescan(&mut self) -> Result<()> {
        self.modules().rescan().await.map(|_| ())
    }

    pub async fn create_topic(
        &mut self,
        id: &str,
        work_directory: impl AsRef<Path>,
    ) -> Result<TopicHandle> {
        self.start(id, Some(work_directory.as_ref().to_owned()))
            .await
    }

    pub async fn open_topic(&mut self, id: &str) -> Result<TopicHandle> {
        self.start(id, None).await
    }

    async fn ensure_closed(&mut self, id: &str) -> Result<()> {
        if let Some((handle, task)) = self.topics.get(id) {
            if !handle.is_stopped() && !task.is_finished() {
                return Err(TopicError::AlreadyOpen(id.into()));
            }
            self.close_topic(id).await?;
        }
        Ok(())
    }

    async fn start(&mut self, id: &str, directory: Option<PathBuf>) -> Result<TopicHandle> {
        self.ensure_closed(id).await?;
        let resources = self.resources.clone();
        let cancel = self.cancel.child_token();
        let key = id.to_owned();
        let (topic, handle) = spawn_blocking(move || {
            let dirs = resources.store.dirs();
            let file = if let Some(directory) = directory {
                let enabled = resources
                    .store
                    .snapshot()
                    .modules()
                    .filter(|(_, loaded)| loaded.info().manifest.default_enabled)
                    .map(|(name, _)| name.to_string())
                    .collect();
                TopicFile::create(dirs, key, &directory, enabled)?
            } else {
                TopicFile::open(dirs, &key)?
            };
            Topic::new(resources, file, cancel)
        })
        .await??;
        self.topics
            .insert(id.to_owned(), (handle.clone(), tokio::spawn(topic.run())));
        Ok(handle)
    }

    pub async fn close_topic(&mut self, id: &str) -> Result<()> {
        if let Some((handle, task)) = self.topics.get_mut(id) {
            handle.shutdown();
            let result = task.await;
            self.topics.remove(id);
            result?;
        }
        Ok(())
    }

    pub async fn shutdown(self) {
        self.cancel.cancel();
        for (_, task) in self.topics.into_values() {
            if let Err(error) = task.await {
                log::warn!("topic exited abnormally: {error}");
            }
        }
        self.resources.registry.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::Allocator;
    use ai::{Content, Message, Role};
    use module::ResourceRegistry;
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::sync::oneshot;
    use utils::dirs::AppDirs;

    #[tokio::test(flavor = "current_thread")]
    async fn a_blocked_module_update_does_not_block_an_agent_turn() {
        let tmp = TempDir::new().unwrap();
        let mut app = Allocator::open(AppDirs::under(tmp.path()), Default::default()).unwrap();
        let topic = app.create_topic("work", tmp.path()).await.unwrap();
        let agent = topic.open_session("draft").await.unwrap();
        let (started, ready) = oneshot::channel();
        let (release, wait) = mpsc::channel();
        let update = app.update(false, move |_| {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5))
                .expect("agent can run during update");
            Ok(())
        });
        let turn = async {
            ready.await.unwrap();
            agent
                .enqueue(
                    None,
                    Message::new(Role::User, vec![Content::new_text("hello")]),
                    None,
                )
                .await
                .unwrap();
            assert!(agent.snapshot().await.unwrap()[0].phase().is_done());
            release.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(update, turn);
        result.unwrap();
        app.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn custom_registry_without_resource_providers_starts_with_empty_typed_view() {
        let tmp = TempDir::new().unwrap();
        let mut app = Allocator::open_with_registry(
            AppDirs::under(tmp.path()),
            Default::default(),
            ResourceRegistry::new(),
            [],
        )
        .unwrap();
        let topic = app.create_topic("work", tmp.path()).await.unwrap();
        let snapshot = topic.snapshot().await.unwrap();
        assert!(snapshot.models.is_empty());
        assert!(snapshot.resources.is_empty());
        app.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn new_topic_selects_manifest_default_enabled_mods() {
        let tmp = TempDir::new().unwrap();
        let mod_root = tmp.path().join("mods/demo");
        fs::create_dir_all(&mod_root).unwrap();
        fs::write(
            mod_root.join("mod.json"),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        )
        .unwrap();
        let mut app = Allocator::open(AppDirs::under(tmp.path()), Default::default()).unwrap();
        let topic = app.create_topic("work", tmp.path()).await.unwrap();
        assert!(
            topic
                .snapshot()
                .await
                .unwrap()
                .enabled_mods
                .contains("demo")
        );
        app.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_model_resource_keeps_diagnostics_and_empty_model_route() {
        let tmp = TempDir::new().unwrap();
        let mod_root = tmp.path().join("mods/demo");
        fs::create_dir_all(mod_root.join("models")).unwrap();
        fs::write(
            mod_root.join("mod.json"),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        )
        .unwrap();
        fs::write(mod_root.join("models/provider.json"), "{ malformed").unwrap();
        let mut registry = ResourceRegistry::new();
        registry.register(module_models::provider()).unwrap();
        let mut app = Allocator::open_with_registry(
            AppDirs::under(tmp.path()),
            Default::default(),
            registry,
            [],
        )
        .unwrap();
        let topic = app.create_topic("work", tmp.path()).await.unwrap();
        let snapshot = topic.snapshot().await.unwrap();
        assert!(snapshot.models.is_empty());
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.resource_type.to_string() == "models")
        );
        app.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn custom_registry_without_mcp_keeps_models_and_prompts_available() {
        let tmp = TempDir::new().unwrap();
        let mod_root = tmp.path().join("mods/demo");
        fs::create_dir_all(mod_root.join("models")).unwrap();
        fs::create_dir_all(mod_root.join("prompts")).unwrap();
        fs::write(
            mod_root.join("mod.json"),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        )
        .unwrap();
        fs::write(
            mod_root.join("models/provider.json"),
            r#"{"provider":"demo","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"key","models":[{"name":"chat"}]}"#,
        )
        .unwrap();
        fs::write(mod_root.join("prompts/system.md"), "system prompt").unwrap();
        fs::create_dir_all(mod_root.join("mcp")).unwrap();
        fs::write(
            mod_root.join("mcp/servers.json"),
            r#"{"remote":{"url":"https://example.invalid/mcp"}}"#,
        )
        .unwrap();
        let mut registry = ResourceRegistry::new();
        registry.register(module_models::provider()).unwrap();
        registry.register(module_prompts::provider()).unwrap();
        let mut app = Allocator::open_with_registry(
            AppDirs::under(tmp.path()),
            Default::default(),
            registry,
            [],
        )
        .unwrap();
        let topic = app.create_topic("work", tmp.path()).await.unwrap();
        let snapshot = topic.snapshot().await.unwrap();
        assert_eq!(snapshot.models.len(), 1);
        assert!(
            snapshot
                .resources
                .iter()
                .any(|item| item.key.resource_type.as_str() == "prompts")
        );
        assert!(
            !snapshot
                .resources
                .iter()
                .any(|item| item.key.resource_type.as_str() == "mcp")
        );
        app.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn custom_registry_without_models_or_skills_keeps_other_resources_typed() {
        let tmp = TempDir::new().unwrap();
        let mod_root = tmp.path().join("mods/demo");
        fs::create_dir_all(mod_root.join("mcp")).unwrap();
        fs::create_dir_all(mod_root.join("models")).unwrap();
        fs::create_dir_all(mod_root.join("skills/example")).unwrap();
        fs::write(
            mod_root.join("mod.json"),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        )
        .unwrap();
        fs::write(
            mod_root.join("mcp/servers.json"),
            r#"{"remote":{"url":"https://example.invalid/mcp"}}"#,
        )
        .unwrap();
        fs::write(
            mod_root.join("models/provider.json"),
            r#"{"provider":"demo","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"key","models":[{"name":"chat"}]}"#,
        )
        .unwrap();
        fs::write(
            mod_root.join("skills/example/SKILL.md"),
            "---\nname: example\ndescription: example skill\n---\nbody",
        )
        .unwrap();
        let mut registry = ResourceRegistry::new();
        registry.register(module_prompts::provider()).unwrap();
        registry.register(module_mcp::provider()).unwrap();
        let mut app = Allocator::open_with_registry(
            AppDirs::under(tmp.path()),
            Default::default(),
            registry,
            [],
        )
        .unwrap();
        let topic = app.create_topic("work", tmp.path()).await.unwrap();
        let snapshot = topic.snapshot().await.unwrap();
        assert!(snapshot.models.is_empty());
        assert!(
            !snapshot
                .resources
                .iter()
                .any(|item| item.key.resource_type.as_str() == "skills")
        );
        assert!(
            snapshot
                .resources
                .iter()
                .any(|item| item.key.resource_type.as_str() == "mcp")
        );
        app.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_prompt_and_mcp_resources_keep_diagnostics_visible() {
        let tmp = TempDir::new().unwrap();
        let mod_root = tmp.path().join("mods/demo");
        fs::create_dir_all(mod_root.join("prompts")).unwrap();
        fs::create_dir_all(mod_root.join("mcp")).unwrap();
        fs::write(
            mod_root.join("mod.json"),
            r#"{"name":"demo","version":"1","default_enabled":true}"#,
        )
        .unwrap();
        fs::write(mod_root.join("prompts/bad.md"), [0xff, 0xfe]).unwrap();
        fs::write(mod_root.join("mcp/servers.json"), "{ malformed").unwrap();
        let mut registry = ResourceRegistry::new();
        registry.register(module_prompts::provider()).unwrap();
        registry.register(module_mcp::provider()).unwrap();
        let mut app = Allocator::open_with_registry(
            AppDirs::under(tmp.path()),
            Default::default(),
            registry,
            [],
        )
        .unwrap();
        let topic = app.create_topic("work", tmp.path()).await.unwrap();
        let diagnostics = topic.snapshot().await.unwrap().diagnostics;
        assert!(
            diagnostics
                .iter()
                .any(|item| item.resource_type.as_str() == "prompts")
        );
        assert!(
            diagnostics
                .iter()
                .any(|item| item.resource_type.as_str() == "mcp")
        );
        assert!(
            !topic
                .snapshot()
                .await
                .unwrap()
                .resources
                .iter()
                .any(|item| matches!(item.key.resource_type.as_str(), "prompts" | "mcp"))
        );
        app.shutdown().await;
    }
}
