use super::coordinator::Coordinator;
use super::events::{Publisher, Scope, SessionView, Subscription};
use super::source::Source;
use super::storage::{self, TopicFile};
use super::{Result, TopicError};
use agent::context::Contexts;
use agent::handler::{Agent, AgentHandle, AgentOptions, PreparedPrompt};
use agent::log::{Log, fold};
use agent::router::Router;
use agent::tree::{NodeId, Spawn};
use serde::Serialize;
use std::collections::BTreeMap;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use utils::dirs::AppDirs;

pub struct TopicState {
    id: String,
    work_directory: PathBuf,
    dirs: AppDirs,
}

impl TopicState {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn work_directory(&self) -> &Path {
        &self.work_directory
    }
    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    Memory,
    Recovered,
}

pub struct SessionSnapshot {
    pub source: HistorySource,
    pub revision: u64,
    pub nodes: BTreeMap<NodeId, NodeSnapshot>,
    /// Prompt for the first task in an empty session
    pub initial_prompt: Option<PreparedPrompt>,
}

pub struct NodeSnapshot {
    pub contexts: Arc<Contexts>,
    pub preview: Option<PreparedPrompt>,
}

type Reply<T> = oneshot::Sender<Result<T>>;

enum Command {
    List(Reply<Vec<String>>),
    Select(String, bool, Reply<()>),
    Subscribe(Option<String>, Reply<Subscription>),
    Open(String, Reply<AgentHandle>),
    Close(String, Reply<()>),
    Snapshot(String, Reply<SessionSnapshot>),
}

#[derive(Clone)]
pub struct TopicHandle {
    state: Arc<TopicState>,
    tx: mpsc::Sender<Command>,
    cancel: CancellationToken,
}

impl TopicHandle {
    pub fn state(&self) -> &TopicState {
        &self.state
    }

    async fn request<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<T> {
        if self.cancel.is_cancelled() {
            return Err(TopicError::Closed);
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(command(tx))
            .await
            .map_err(|_| TopicError::Closed)?;
        rx.await.map_err(|_| TopicError::Closed)?
    }

    pub async fn enable_mod(&self, name: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Select(name.into(), true, tx))
            .await
    }

    pub async fn disable_mod(&self, name: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Select(name.into(), false, tx))
            .await
    }

    pub async fn subscribe(&self) -> Result<Subscription> {
        self.request(|tx| Command::Subscribe(None, tx)).await
    }

    pub async fn subscribe_session(&self, id: impl Into<String>) -> Result<Subscription> {
        self.request(|tx| Command::Subscribe(Some(id.into()), tx))
            .await
    }

    pub async fn list_sessions(&self) -> Result<Vec<String>> {
        self.request(Command::List).await
    }

    pub async fn open_session(&self, id: impl Into<String>) -> Result<AgentHandle> {
        self.request(|tx| Command::Open(id.into(), tx)).await
    }

    pub async fn close_session(&self, id: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Close(id.into(), tx)).await
    }

    pub async fn session_snapshot(&self, id: impl Into<String>) -> Result<SessionSnapshot> {
        self.request(|tx| Command::Snapshot(id.into(), tx)).await
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
    }
    pub fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.tx.is_closed()
    }
}

struct Session {
    handle: AgentHandle,
    task: JoinHandle<()>,
}

impl Session {
    async fn stop(self) {
        self.handle.shutdown();
        if let Err(error) = self.task.await {
            log::warn!("session exited abnormally: {error}");
        }
    }
}

struct SessionGuard {
    publisher: Publisher,
    topic: String,
    session: String,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.publisher
            .lock()
            .unwrap()
            .end_session(&self.topic, &self.session);
    }
}

pub(crate) struct Topic {
    resources: Arc<Coordinator>,
    state: Arc<TopicState>,
    source: Arc<Source>,
    cancel: CancellationToken,
    commands: mpsc::Receiver<Command>,
    sessions: BTreeMap<String, Session>,
}

impl Drop for Topic {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.resources.detach(&self.state.id, &self.source);
    }
}

impl Topic {
    pub fn new(
        resources: Arc<Coordinator>,
        file: TopicFile,
        cancel: CancellationToken,
    ) -> Result<(Self, TopicHandle)> {
        let source = resources.attach(file.clone())?;
        let state = Arc::new(TopicState {
            id: file.id,
            work_directory: file.work_directory,
            dirs: resources.store.dirs().clone(),
        });
        let (tx, commands) = mpsc::channel(64);
        let handle = TopicHandle {
            state: state.clone(),
            tx,
            cancel: cancel.clone(),
        };
        Ok((
            Self {
                state,
                resources,
                source,
                cancel,
                commands,
                sessions: BTreeMap::new(),
            },
            handle,
        ))
    }

    pub async fn run(mut self) {
        let _guard = self.cancel.clone().drop_guard();
        loop {
            let command = tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                command = self.commands.recv() => match command {
                    Some(command) => command,
                    None => break,
                },
            };
            match command {
                Command::Select(name, enable, reply) => {
                    let _ = reply.send(self.resources.select(&self.state.id, name, enable));
                }
                Command::Subscribe(session, reply) => {
                    let _ = reply.send(self.subscribe(session).await);
                }
                Command::List(reply) => {
                    let dir = self.state.dirs.topic_dir(&self.state.id);
                    let _ = reply.send(storage::list(&dir));
                }
                Command::Open(id, reply) => {
                    let _ = reply.send(self.open_session(id).await);
                }
                Command::Close(id, reply) => {
                    let _ = reply.send(self.close_session(id).await);
                }
                Command::Snapshot(id, reply) => {
                    let _ = reply.send(self.snapshot(&id).await);
                }
            }
        }
        self.commands.close();
        self.cancel.cancel();
        for session in mem::take(&mut self.sessions).into_values() {
            session.stop().await;
        }
    }

    async fn subscribe(&mut self, session: Option<String>) -> Result<Subscription> {
        let mut recovered = None;
        if let Some(id) = &session {
            if let Some(handle) = self.active(id).await {
                // Wait for previously queued input before subscribing
                handle.snapshot().await?;
            } else {
                let path = storage::session_path(&self.state.dirs, &self.state.id, id)?;
                let history = Log::read(&path);
                let nodes = fold(history.clone());
                recovered = Some(SessionView::new(history, &nodes, HistorySource::Recovered));
            }
        }
        let scope = Scope::Topic(self.state.id.clone(), session);
        Ok(self
            .resources
            .events
            .lock()
            .unwrap()
            .subscribe(scope, recovered))
    }

    async fn active(&mut self, id: &str) -> Option<AgentHandle> {
        let session = self.sessions.get(id)?;
        if !session.handle.is_stopped() && !session.task.is_finished() {
            return Some(session.handle.clone());
        }
        if let Some(session) = self.sessions.remove(id) {
            session.stop().await;
        }
        None
    }

    async fn open_session(&mut self, id: String) -> Result<AgentHandle> {
        if let Some(handle) = self.active(&id).await {
            return Ok(handle);
        }
        let session = storage::session_path(&self.state.dirs, &self.state.id, &id)?;
        let history = Log::read(&session);
        let nodes = fold(history.clone());
        let view = SessionView::new(history, &nodes, HistorySource::Memory);
        let (agent, handle) = Agent::from_nodes(
            AgentOptions {
                cancel: self.cancel.child_token(),
                router: Router::new(),
                session,
            },
            nodes,
        );
        let topic = self.state.id.clone();
        let key = id.clone();
        let publisher = self.resources.events.clone();
        publisher.lock().unwrap().session(&topic, id.clone(), view);
        let guard = SessionGuard {
            publisher: publisher.clone(),
            topic: topic.clone(),
            session: id.clone(),
        };
        let agent = agent
            .with_source(self.source.clone())
            .with_observer(Arc::new(move |node, context| {
                publisher
                    .lock()
                    .unwrap()
                    .observe(&topic, &key, node, context);
            }));
        let task = tokio::spawn(async move {
            let _guard = guard;
            agent.run().await;
        });
        self.sessions.insert(
            id,
            Session {
                task,
                handle: handle.clone(),
            },
        );
        Ok(handle)
    }

    async fn close_session(&mut self, id: String) -> Result<()> {
        storage::validate_id(&id)?;
        let session = self
            .sessions
            .remove(&id)
            .ok_or(TopicError::MissingSession(id))?;
        session.stop().await;
        Ok(())
    }

    async fn snapshot(&mut self, id: &str) -> Result<SessionSnapshot> {
        let (source, histories) = if let Some(handle) = self.active(id).await {
            (HistorySource::Memory, handle.snapshot().await?)
        } else {
            let path = storage::session_path(&self.state.dirs, &self.state.id, id)?;
            (HistorySource::Recovered, Agent::read_snapshot(&path))
        };
        let cache = self.source.current();
        let initial_prompt = if histories.is_empty() {
            cache.prepare(&Contexts::default())
        } else {
            None
        };
        let nodes = histories
            .into_iter()
            .map(|node| {
                let preview = if node.spawn().is_some_and(Spawn::is_call) {
                    None
                } else {
                    cache.prepare(node.contexts())
                };
                (
                    node.id(),
                    NodeSnapshot {
                        contexts: node.share_contexts(),
                        preview,
                    },
                )
            })
            .collect();
        Ok(SessionSnapshot {
            source,
            revision: cache.state.revision,
            nodes,
            initial_prompt,
        })
    }
}
