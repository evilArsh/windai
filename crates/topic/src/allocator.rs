use super::coordinator::Coordinator;
use super::storage::TopicFile;
use super::topic::Topic;
use super::{Result, TopicError, TopicHandle};
use mcp::McpOptions;
use module::{ModInfo, ModuleStore};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use utils::dirs::AppDirs;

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

    pub fn list(&self) -> Vec<ModInfo> {
        self.resources.store.list()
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
        self.ensure_closed(id).await?;
        let enabled = self
            .resources
            .store
            .snapshot()
            .modules()
            .filter(|(_, loaded)| loaded.default_enabled())
            .map(|(name, _)| name.to_owned())
            .collect();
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
        let id = file.id.clone();
        let (topic, handle) = Topic::new(self.resources.clone(), file, self.cancel.child_token())?;
        self.topics
            .insert(id, (handle.clone(), tokio::spawn(topic.run())));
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
