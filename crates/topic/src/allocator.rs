use super::coordinator::Coordinator;
use super::events::{Scope, Subscription};
use super::storage::TopicFile;
use super::topic::Topic;
use super::{Result, TopicError, TopicHandle};
use mcp::{McpOptions, RegistryHandle};
use module::{ModInfo, ModuleStore, View};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use utils::dirs::AppDirs;

/// 独占应用目录，串行发布资源并管理主题任务
pub struct Allocator {
    resources: Arc<Coordinator>,
    cancel: CancellationToken,
    topics: BTreeMap<String, (TopicHandle, JoinHandle<()>)>,
}

impl Allocator {
    pub fn open(dirs: AppDirs, options: McpOptions) -> Result<Self> {
        Ok(Self {
            resources: Arc::new(Coordinator::open(dirs, options)?),
            cancel: CancellationToken::new(),
            topics: BTreeMap::new(),
        })
    }

    pub fn registry(&self) -> &RegistryHandle {
        &self.resources.registry
    }
    pub fn snapshot(&self) -> Arc<View> {
        self.resources.store.snapshot()
    }
    pub fn list(&self) -> Vec<ModInfo> {
        self.resources.store.list()
    }

    pub fn subscribe(&self) -> Subscription {
        self.resources
            .events
            .lock()
            .unwrap()
            .subscribe(Scope::Global, None)
    }

    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<ModInfo> {
        self.resources.update(false, |store| store.load(path))
    }
    pub fn unload(&mut self, name: &str) -> Result<()> {
        self.resources.update(false, |store| store.unload(name))
    }
    pub fn rescan(&mut self) -> Result<()> {
        self.resources.update(true, ModuleStore::rescan)
    }

    pub async fn create_topic(
        &mut self,
        id: &str,
        work_directory: impl AsRef<Path>,
    ) -> Result<TopicHandle> {
        let enabled = self
            .snapshot()
            .modules()
            .filter(|(_, loaded)| loaded.default_enabled())
            .map(|(name, _)| name.to_owned())
            .collect();
        self.create_topic_with_mods(id, work_directory, enabled)
            .await
    }

    pub async fn create_topic_with_mods(
        &mut self,
        id: &str,
        work_directory: impl AsRef<Path>,
        enabled: BTreeSet<String>,
    ) -> Result<TopicHandle> {
        self.ensure_closed(id).await?;
        let view = self.snapshot();
        if let Some(name) = enabled.iter().find(|name| view.get(name).is_none()) {
            return Err(TopicError::UnknownMod(name.clone()));
        }
        let file = TopicFile::create(
            self.resources.store.dirs(),
            id.into(),
            work_directory.as_ref(),
            enabled,
        )?;
        self.start(file)
    }

    pub async fn open_topic(&mut self, id: &str) -> Result<TopicHandle> {
        self.ensure_closed(id).await?;
        let file = TopicFile::open(self.resources.store.dirs(), id)?;
        self.start(file)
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

    fn start(&mut self, file: TopicFile) -> Result<TopicHandle> {
        let (topic, handle) = Topic::new(self.resources.clone(), file, self.cancel.child_token())?;
        self.topics.insert(
            handle.state().id().into(),
            (handle.clone(), tokio::spawn(topic.run())),
        );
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
