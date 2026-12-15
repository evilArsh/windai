use super::coordinator::{Coordinator, Selection};
use super::events::forward_session;
use super::source::{Source, TopicSnapshot};
use super::storage::{self, SessionInfo, TopicFile};
use super::{Result, TopicError, TopicEvent};
use agent::context::ModelId;
use agent::handler::{Agent, AgentHandle, AgentOptions};
use agent::router::Router;
use mcp::McpEvent;
use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio_util::sync::CancellationToken;

type Reply<T> = oneshot::Sender<Result<T>>;

enum Command {
    Subscribe(Reply<broadcast::Receiver<TopicEvent>>),
    Snapshot(Reply<TopicSnapshot>),
    Select(Selection, Reply<()>),
    ListSessions(Reply<Vec<SessionInfo>>),
    Open(String, Reply<AgentHandle>),
    Close(String, Reply<()>),
}

#[derive(Clone)]
pub struct TopicHandle {
    tx: mpsc::Sender<Command>,
    cancel: CancellationToken,
}

impl TopicHandle {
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

    pub async fn close_session(&self, id: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Close(id.into(), tx)).await
    }

    pub(crate) fn shutdown(&self) {
        self.cancel.cancel();
    }

    pub(crate) fn is_stopped(&self) -> bool {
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
        let source = resources.attach(file)?;
        let (tx, commands) = mpsc::channel(64);
        let handle = TopicHandle {
            tx,
            cancel: cancel.clone(),
        };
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
                    spawn_blocking(move || {
                        let _ = reply.send(storage::list_sessions(&dir));
                    });
                }
                Command::Open(id, reply) => {
                    let _ = reply.send(self.open_session(id).await);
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
        let job = tokio::spawn(agent.with_source(self.source.clone()).run());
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

    async fn close_session(&mut self, id: String) -> Result<()> {
        storage::validate_id(&id)?;
        let session = self
            .sessions
            .remove(&id)
            .ok_or(TopicError::MissingSession(id))?;
        session.stop().await;
        Ok(())
    }
}
