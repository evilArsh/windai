use super::coordinator::Coordinator;
use super::source::Source;
use super::storage::{self, TopicFile};
use super::{Result, TopicError};
use agent::handler::{Agent, AgentHandle, AgentOptions};
use agent::router::Router;
use std::collections::BTreeMap;
use std::mem;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

type Reply<T> = oneshot::Sender<Result<T>>;

enum Command {
    Select(String, bool, Reply<()>),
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

    pub async fn enable_mod(&self, name: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Select(name.into(), true, tx))
            .await
    }

    pub async fn disable_mod(&self, name: impl Into<String>) -> Result<()> {
        self.request(|tx| Command::Select(name.into(), false, tx))
            .await
    }

    pub async fn open_session(&self, id: impl Into<String>) -> Result<AgentHandle> {
        self.request(|tx| Command::Open(id.into(), tx)).await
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
                command = self.commands.recv() => match command {
                    Some(command) => command,
                    None => break,
                },
            };
            match command {
                Command::Select(name, enable, reply) => {
                    let _ = reply.send(self.resources.select(&self.id, name, enable));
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
    }

    async fn open_session(&mut self, id: String) -> Result<AgentHandle> {
        if let Some(session) = self.sessions.get(&id) {
            if !session.handle.is_stopped() && !session.task.is_finished() {
                return Ok(session.handle.clone());
            }
            self.close_session(id.clone()).await?;
        }
        let session = storage::session_path(self.resources.store.dirs(), &self.id, &id)?;
        let (agent, handle) = Agent::new(AgentOptions {
            cancel: self.cancel.child_token(),
            router: Router::new(),
            session,
        });
        let task = tokio::spawn(agent.with_source(self.source.clone()).run());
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
