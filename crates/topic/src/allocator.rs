use super::coordinator::Coordinator;
use super::storage::TopicFile;
use super::topic::Topic;
use super::{Modules, Result, TopicError, TopicHandle};
use mcp::McpOptions;
use module::{ModInfo, ModuleStore};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::{JoinHandle, spawn_blocking};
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
        let name = name.to_owned();
        self.update(false, move |store| store.unload(&name)).await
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
                    .filter(|(_, loaded)| loaded.default_enabled())
                    .map(|(name, _)| name.to_owned())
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
}
