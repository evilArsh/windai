use super::coordinator::{Coordinator, Selection};
use super::events::forward_session;
use super::source::{Source, TopicSnapshot};
use super::storage::{self, SessionInfo, TopicFile};
use super::{Result, Runtime, TopicError, TopicEvent};
use agent::context::ModelId;
use agent::handler::{Agent, AgentHandle, AgentOptions};
use agent::router::Router;
use agent::tree::Node;
use mcp::McpEvent;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::sync::{Arc, Weak};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio_util::sync::CancellationToken;

type Reply<T> = oneshot::Sender<Result<T>>;

pub(crate) enum Command {
    Subscribe(Reply<broadcast::Receiver<TopicEvent>>),
    Snapshot(Reply<TopicSnapshot>),
    Select(Selection, Reply<()>),
    ListSessions(Reply<Vec<SessionInfo>>),
    Open(String, Reply<AgentHandle>),
    Close(String, Reply<()>),
    CloseIdle(String, Reply<()>),
    Runtime(Reply<Runtime>),
    Active(String, Reply<Option<AgentHandle>>),
    OpenIds(Reply<Vec<String>>),
    Create(String, Reply<AgentHandle>),
    History(String, Reply<Vec<Node>>),
}

#[derive(Clone)]
pub struct TopicHandle(Arc<Endpoint>);

pub struct Scope(Weak<Endpoint>);

impl Scope {
    pub(crate) fn handle(&self) -> Result<TopicHandle> {
        self.0.upgrade().map(TopicHandle).ok_or(TopicError::Closed)
    }
}

struct Endpoint {
    id: String,
    tx: mpsc::Sender<Command>,
    cancel: CancellationToken,
}

impl TopicHandle {
    pub(crate) fn channel(
        id: String,
        cancel: CancellationToken,
    ) -> (Self, mpsc::Receiver<Command>) {
        let (tx, commands) = mpsc::channel(64);
        (Self(Arc::new(Endpoint { id, tx, cancel })), commands)
    }

    pub fn scope(&self) -> Scope {
        Scope(Arc::downgrade(&self.0))
    }

    pub fn id(&self) -> &str {
        &self.0.id
    }

    pub async fn session_history(&self, id: &str) -> Result<Vec<Node>> {
        if let Some(handle) = self.active_session(id).await? {
            return Ok(handle.snapshot().await?);
        }
        self.request(|tx| Command::History(id.to_owned(), tx)).await
    }

    pub async fn active_session(&self, id: &str) -> Result<Option<AgentHandle>> {
        storage::validate_id(id)?;
        self.request(|tx| Command::Active(id.to_owned(), tx)).await
    }

    pub async fn open_session_ids(&self) -> Result<Vec<String>> {
        self.request(Command::OpenIds).await
    }

    pub async fn create_session(&self, id: impl Into<String>) -> Result<AgentHandle> {
        self.request(|tx| Command::Create(id.into(), tx)).await
    }

    /// Persist top-level request overrides shared by the topic's sessions.
    pub async fn update_config(&self, config: Map<String, Value>) -> Result<()> {
        self.request(|tx| Command::Select(Selection::Config(config), tx))
            .await
    }

    pub async fn set_model_enabled(&self, id: ModelId, enabled: bool) -> Result<()> {
        self.request(|tx| Command::Select(Selection::Model(id, enabled), tx))
            .await
    }

    async fn request<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<T> {
        if self.0.cancel.is_cancelled() {
            return Err(TopicError::Closed);
        }
        let (tx, rx) = oneshot::channel();
        self.0
            .tx
            .send(command(tx))
            .await
            .map_err(|_| TopicError::Closed)?;
        rx.await.map_err(|_| TopicError::Closed)?
    }

    /// Observe live events. Obtain session history with `AgentHandle::snapshot`.
    pub async fn subscribe(&self) -> Result<broadcast::Receiver<TopicEvent>> {
        self.request(Command::Subscribe).await
    }

    pub async fn snapshot(&self) -> Result<TopicSnapshot> {
        self.request(Command::Snapshot).await
    }

    /// Enable exactly these models among the currently visible ones.
    /// An empty set disables all visible models. Newly added models default to enabled.
    pub async fn set_models(&self, models: BTreeSet<ModelId>) -> Result<()> {
        self.request(|tx| Command::Select(Selection::Models(models), tx))
            .await
    }

    pub async fn enable_mod(&self, name: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Select(Selection::Mod(name.into(), true), tx))
            .await
    }

    pub async fn disable_mod(&self, name: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Select(Selection::Mod(name.into(), false), tx))
            .await
    }

    pub async fn open_session(&self, id: impl Into<String>) -> Result<AgentHandle> {
        self.request(|tx| Command::Open(id.into(), tx)).await
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionInfo>> {
        self.request(Command::ListSessions).await
    }

    pub async fn runtime(&self) -> Result<Runtime> {
        self.request(Command::Runtime).await
    }

    pub async fn close_idle_session(&self, id: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::CloseIdle(id.into(), tx)).await
    }

    pub async fn close_session(&self, id: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Close(id.into(), tx)).await
    }

    pub(crate) fn shutdown(&self) {
        self.0.cancel.cancel();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.0.cancel.is_cancelled() || self.0.tx.is_closed()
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

pub(crate) struct Topic {
    id: String,
    resources: Arc<Coordinator>,
    source: Arc<Source>,
    cancel: CancellationToken,
    commands: mpsc::Receiver<Command>,
    mcp: broadcast::Receiver<McpEvent>,
    sessions: BTreeMap<String, Session>,
}

impl Drop for Topic {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.resources.detach(&self.id);
    }
}

impl Topic {
    pub fn new(
        resources: Arc<Coordinator>,
        file: TopicFile,
        cancel: CancellationToken,
    ) -> Result<(Self, TopicHandle)> {
        let id = file.id.clone();
        let mcp = resources.registry.subscribe();
        let (handle, commands) = TopicHandle::channel(id.clone(), cancel.clone());
        let source = resources.attach(file, &handle)?;
        Ok((
            Self {
                id,
                resources,
                source,
                cancel,
                commands,
                mcp,
                sessions: BTreeMap::new(),
            },
            handle,
        ))
    }

    pub async fn run(mut self) {
        loop {
            let command = tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                event = self.mcp.recv() => {
                    match event {
                        Ok(event) => self.source.forward_mcp(event),
                        Err(broadcast::error::RecvError::Lagged(_)) => (),
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                    continue;
                }
                command = self.commands.recv() => match command {
                    Some(command) => command,
                    None => break,
                },
            };
            match command {
                Command::Subscribe(reply) => {
                    let _ = reply.send(Ok(self.source.events.subscribe()));
                }
                Command::Snapshot(reply) => {
                    let resources = self.resources.clone();
                    let id = self.id.clone();
                    let result = spawn_blocking(move || resources.snapshot(&id)).await;
                    let _ = reply.send(result.map_err(TopicError::from).and_then(|result| result));
                }
                Command::Select(selection, reply) => {
                    let _ = reply.send(self.resources.select(&self.id, selection).await);
                }
                Command::ListSessions(reply) => {
                    let dir = self.resources.store.dirs().topic_dir(&self.id);
                    let open = self.open_session_ids();
                    spawn_blocking(move || {
                        let _ = reply.send(storage::list_sessions(&dir, &open));
                    });
                }
                Command::History(id, reply) => {
                    let resources = self.resources.clone();
                    let topic = self.id.clone();
                    spawn_blocking(move || {
                        let result = storage::session_path(resources.store.dirs(), &topic, &id)
                            .and_then(|path| {
                                if !path.is_file() {
                                    return Err(TopicError::MissingSession(id));
                                }
                                Ok(Agent::read_snapshot(&path))
                            });
                        let _ = reply.send(result);
                    });
                }
                Command::Active(id, reply) => {
                    let _ = reply.send(Ok(self
                        .sessions
                        .get(&id)
                        .filter(|s| !s.handle.is_stopped())
                        .map(|s| s.handle.clone())));
                }
                Command::OpenIds(reply) => {
                    let _ = reply.send(Ok(self.open_session_ids()));
                }
                Command::Create(id, reply) => {
                    let _ = reply.send(self.create_session(id).await);
                }
                Command::Open(id, reply) => {
                    let _ = reply.send(self.open_session(id).await);
                }
                Command::Runtime(reply) => {
                    let _ = reply.send(Ok(self.source.runtime.clone()));
                }
                Command::CloseIdle(id, reply) => {
                    let _ = reply.send(self.close_idle_session(id).await);
                }
                Command::Close(id, reply) => {
                    let _ = reply.send(self.close_session(id).await);
                }
            }
        }
        self.commands.close();
        self.cancel.cancel();
        for session in mem::take(&mut self.sessions).into_values() {
            session.stop().await;
        }
        // Detaching may wait for a module scan to release the coordinator.
        if let Err(error) = spawn_blocking(move || drop(self)).await {
            log::warn!("cannot detach topic: {error}");
        }
    }

    fn open_session_ids(&self) -> Vec<String> {
        self.sessions
            .iter()
            .filter(|(_, session)| !session.handle.is_stopped())
            .map(|(id, _)| id.clone())
            .collect()
    }

    async fn create_session(&mut self, id: String) -> Result<AgentHandle> {
        let path = storage::session_path(self.resources.store.dirs(), &self.id, &id)?;
        tokio::fs::File::create_new(&path)
            .await
            .map_err(|e| super::error::io(&path, e))?;
        self.open_session(id).await
    }

    async fn open_session(&mut self, id: String) -> Result<AgentHandle> {
        if let Some(session) = self.sessions.get(&id) {
            if !session.handle.is_stopped() && !session.task.is_finished() {
                return Ok(session.handle.clone());
            }
            self.close_session(id.clone()).await?;
        }
        let resources = self.resources.clone();
        let topic = self.id.clone();
        let key = id.clone();
        let cancel = self.cancel.child_token();
        let (agent, handle) = spawn_blocking(move || {
            let session = storage::session_path(resources.store.dirs(), &topic, &key)?;
            Ok::<_, TopicError>(Agent::new(AgentOptions {
                cancel,
                router: Router::new(),
                session,
            }))
        })
        .await??;
        let events = handle.subscribe();
        let job = tokio::spawn(
            agent
                .with_session(self.id.clone(), id.clone())
                .with_source(self.source.clone())
                .run(),
        );
        let task = tokio::spawn(forward_session(
            self.source.events.clone(),
            id.clone(),
            events,
            job,
        ));
        self.sessions.insert(
            id,
            Session {
                task,
                handle: handle.clone(),
            },
        );
        Ok(handle)
    }

    async fn close_idle_session(&mut self, id: String) -> Result<()> {
        storage::validate_id(&id)?;
        let session = self
            .sessions
            .get(&id)
            .ok_or_else(|| TopicError::MissingSession(id.clone()))?;
        if !session.handle.is_stopped() && !session.handle.shutdown_if_idle().await? {
            return Err(TopicError::ActiveSession);
        }
        self.close_session(id).await
    }

    async fn close_session(&mut self, id: String) -> Result<()> {
        storage::validate_id(&id)?;
        let session = self
            .sessions
            .remove(&id)
            .ok_or_else(|| TopicError::MissingSession(id.clone()))?;
        session.stop().await;
        let _ = self
            .source
            .events
            .send(TopicEvent::SessionClosed { session_id: id });
        Ok(())
    }
}
