mod tasks;

use crate::context::{Context, Contexts, Kind, PromptChanges, PromptSources};
use crate::error::{CoreError, Result};
use crate::jobs::{JobDispatcher, TaskContext};
use crate::log::{Log, fold};
use crate::router::Router;
use crate::tools::{AgentCaller, SessionIdentity};
use crate::tree::event::{Effect, Event};
use crate::tree::{JobId, Node, NodeId, Spawn, Tree};
use ::tools::Extensions;
use ai::{Content, Message, Role};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
pub use tasks::{CancelReport, CancelStatus, WaitResult};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Maximum number of events the event loop can backlog
const EVENT_CAPACITY: usize = 1024;

/// Maximum number of log entries a subscriber can lag behind
const SUBSCRIBER_CAPACITY: usize = 256;

#[derive(Clone, Copy)]
pub(crate) struct Caller {
    pub model: NodeId,
    pub executor: NodeId,
    pub job: JobId,
}

pub(crate) enum Command {
    Cancel {
        target: Option<NodeId>,
        caller: Option<Caller>,
        reply: oneshot::Sender<CancelReport>,
    },
    Event(Event),
    Apply(Event, oneshot::Sender<()>),
    ShutdownIfIdle(oneshot::Sender<bool>),
    Snapshot(oneshot::Sender<Vec<Node>>),
    Node(NodeId, oneshot::Sender<Option<Node>>),
    Router(oneshot::Sender<Arc<Router>>),
}

#[derive(Clone)]
pub struct AgentHandle {
    event_tx: mpsc::Sender<Command>,
    events: broadcast::Sender<Context>,
    cancel: CancellationToken,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PreparedPrompt {
    Full {
        text: String,
        sources: PromptSources,
    },
    Delta {
        text: String,
        changes: PromptChanges,
    },
}

impl PreparedPrompt {
    pub fn message(&self) -> Message {
        let (role, text) = match self {
            Self::Full { text, .. } => (Role::System, text),
            Self::Delta { text, .. } => (Role::User, text),
        };
        Message::new(role, vec![Content::new_text(text.clone())])
    }
}

pub trait TaskSource: Send + Sync {
    fn prepare(&self, history: &Contexts) -> Option<PreparedPrompt>;
    fn router(&self) -> Arc<Router>;
}

impl AgentHandle {
    async fn command(&self, command: Command) -> Result<()> {
        if self.is_stopped() {
            return Err(CoreError::Closed);
        }
        self.event_tx
            .send(command)
            .await
            .map_err(|_| CoreError::Closed)
    }

    async fn send(&self, event: Event) -> Result<()> {
        self.request(|reply| Command::Apply(event, reply)).await
    }

    async fn request<T>(&self, build: impl FnOnce(oneshot::Sender<T>) -> Command) -> Result<T> {
        let (reply, rx) = oneshot::channel();
        self.command(build(reply)).await?;
        rx.await.map_err(|_| CoreError::Closed)
    }

    pub async fn snapshot(&self) -> Result<Vec<Node>> {
        self.request(Command::Snapshot).await
    }

    pub async fn node(&self, id: NodeId) -> Result<Node> {
        self.request(|reply| Command::Node(id, reply))
            .await?
            .ok_or_else(|| CoreError::Denied(format!("unknown node {id}")))
    }

    pub async fn router(&self) -> Result<Arc<Router>> {
        self.request(Command::Router).await
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Context> {
        self.events.subscribe()
    }

    pub async fn enqueue(&self, node: Option<NodeId>, input: Message) -> Result<()> {
        if !input.role.is_user() || input.content.is_empty() {
            return Err(CoreError::Denied("expected a nonempty user message".into()));
        }
        if input
            .content
            .iter()
            .any(|content| matches!(content, Content::ToolCallReq { .. }))
        {
            return Err(CoreError::Denied(
                "tool calls cannot be enqueued as input".into(),
            ));
        }
        self.send(Event::Enqueue { node, input }).await
    }

    pub async fn append_prompt(&self, node: Option<NodeId>, prompt: Message) -> Result<()> {
        if !matches!(prompt.role, Role::User | Role::System) {
            return Err(CoreError::Denied("expected a user or system prompt".into()));
        }
        self.send(Event::AppendPrompt { node, prompt }).await
    }

    pub async fn approve(&self, node: NodeId, call_id: impl Into<String>) -> Result<()> {
        self.send(Event::Approve {
            node,
            call_id: call_id.into(),
        })
        .await
    }

    pub async fn deny(
        &self,
        node: NodeId,
        call_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<()> {
        self.send(Event::Deny {
            node,
            call_id: call_id.into(),
            reason: reason.into(),
        })
        .await
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
    }

    pub async fn shutdown_if_idle(&self) -> Result<bool> {
        self.request(Command::ShutdownIfIdle).await
    }

    pub fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.event_tx.is_closed()
    }
}

pub struct AgentOptions {
    pub cancel: CancellationToken,
    pub router: Router,
    /// Path of the session jsonl
    pub session: PathBuf,
}

pub struct Agent {
    tree: Tree,
    log: Log,
    event_rx: mpsc::Receiver<Command>,
    handle: Arc<AgentHandle>,
    session: Option<Arc<SessionIdentity>>,
    job: JobDispatcher,
    router: Arc<Router>,
}

impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let nodes = Self::read_snapshot(&options.session);
        Self::from_nodes(options, nodes)
    }

    pub fn from_nodes(options: AgentOptions, nodes: Vec<Node>) -> (Self, AgentHandle) {
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let (events, _) = broadcast::channel(SUBSCRIBER_CAPACITY);
        let handle = AgentHandle {
            event_tx: event_tx.clone(),
            events: events.clone(),
            cancel: options.cancel.clone(),
        };
        let agent = Self {
            tree: Tree::restore(nodes, events),
            log: Log::open(options.session),
            event_rx,
            handle: Arc::new(handle.clone()),
            session: None,
            job: JobDispatcher::new(event_tx),
            router: Arc::new(options.router),
        };
        (agent, handle)
    }

    pub fn with_session(
        mut self,
        topic_id: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Self {
        self.session = Some(Arc::new(SessionIdentity {
            topic_id: topic_id.into(),
            session_id: session_id.into(),
        }));
        self
    }

    pub fn with_source(mut self, source: Arc<dyn TaskSource>) -> Self {
        self.tree.source = Some(source);
        self
    }

    pub fn read_snapshot(path: &Path) -> Vec<Node> {
        fold(Log::read(path))
    }

    pub fn start(options: AgentOptions) -> AgentHandle {
        let (agent, handle) = Self::new(options);
        tokio::spawn(agent.run());
        handle
    }

    pub async fn run(mut self) {
        let _guard = self.handle.cancel.clone().drop_guard();
        loop {
            tokio::select! {
                biased;
                () = self.handle.cancel.cancelled() => break,
                event = self.event_rx.recv() => match event {
                    Some(Command::Event(event)) => self.apply(event),
                    Some(Command::Apply(event, reply)) => {
                        self.apply(event);
                        let _ = reply.send(());
                    }
                    Some(Command::ShutdownIfIdle(reply)) => {
                        if self.tree.is_quiescent() {
                            self.event_rx.close();
                            self.handle.shutdown();
                            let _ = reply.send(true);
                            break;
                        }
                        let _ = reply.send(false);
                    }
                    Some(Command::Cancel { target, caller, reply }) => {
                        let _ = reply.send(self.cancel_nodes(target, caller));
                    }
                    Some(Command::Router(reply)) => {
                        let _ = reply.send(self.router());
                    }
                    Some(Command::Node(id, reply)) => {
                        let _ = reply.send(self.tree.node(id).cloned());
                    }
                    Some(Command::Snapshot(reply)) => {
                        let _ = reply.send(self.tree.nodes().cloned().collect());
                    },
                    None => break,
                },
            }
        }
        self.apply(Event::Shutdown);
        self.job.shutdown().await;
    }

    fn apply(&mut self, event: Event) {
        let mut effects = VecDeque::from(self.tree.reduce(event));
        while let Some(effect) = effects.pop_front() {
            let next = match effect {
                Effect::Record(context) => self.record(context),
                Effect::Launch { node } => self.launch(node),
                Effect::Stop { node, job } => {
                    self.job.stop(node, job);
                    None
                }
            };
            if let Some(event) = next {
                effects.extend(self.tree.reduce(event));
            }
        }
    }

    fn record(&mut self, context: Context) -> Option<Event> {
        debug_assert!(
            !context.is_request_context()
                || self.tree.node(context.node).is_some_and(|node| node
                    .contexts()
                    .entries()
                    .iter()
                    .any(|entry| entry.id == context.id)),
            "record a request after adding it to the node"
        );
        if !matches!(context.data, Kind::Fault { .. }) && !self.tree.restorable(context.node) {
            return None;
        }
        let error = self.log.append(&context).err()?;
        log::warn!("cannot append session record {}: {error}", context.id);
        if matches!(context.data, Kind::Fault { .. }) {
            return None;
        }
        Some(Event::RecordFailed {
            node: context.node,
            structural: matches!(context.data, Kind::Spawn { .. } | Kind::Fork { .. }),
            error: error.to_string(),
        })
    }

    fn router(&self) -> Arc<Router> {
        self.tree
            .source
            .as_ref()
            .map_or_else(|| self.router.clone(), |source| source.router())
    }

    fn launch(&mut self, node_id: NodeId) -> Option<Event> {
        let node = self.tree.node(node_id)?;
        let job_id = node.job()?;
        let router = self.router();
        let is_model = !node.spawn().is_some_and(Spawn::is_call);
        let fallback = is_model
            && !node
                .spawn()
                .is_some_and(|spawn| router.available(spawn.tool()));
        let select = is_model && (fallback || node.model().is_none());
        if fallback {
            if node.parent().is_some() {
                let error = if node.spawn().is_some_and(|spawn| spawn.options.approval) {
                    "approved model is unavailable"
                } else {
                    "requested model is unavailable"
                };
                return Some(Event::Failed {
                    node: node_id,
                    job: Some(job_id),
                    error: error.into(),
                });
            }
            let Some(tool) = router.pick_model_tool() else {
                return Some(Event::Failed {
                    node: node_id,
                    job: Some(job_id),
                    error: "no model can serve the node".into(),
                });
            };
            self.tree.node_mut(node_id)?.set_tool(tool);
        }
        let node = self.tree.node_mut(node_id)?;
        if is_model {
            node.active_model = router.model_run(node.spawn()?.tool());
        }
        let mut extensions = Extensions::default();
        if !is_model && let Some(model) = node.parent() {
            if let Some(session) = &self.session {
                extensions.insert(Arc::clone(session));
            }
            extensions.insert(Arc::new(AgentCaller {
                handle: Arc::downgrade(&self.handle),
                session: self.session.clone(),
                caller: Caller {
                    model,
                    executor: node_id,
                    job: job_id,
                },
            }));
        }
        let contexts = node.share_contexts();
        let ctx = TaskContext {
            node: node_id,
            job: job_id,
            cancel: self.handle.cancel.child_token(),
            extensions,
        };
        log::debug!("[Agent Launch] {node}");

        match router.build(node.spawn_mut()?, contexts) {
            Ok(task) => {
                self.job.dispatch(ctx, task);
                if !select {
                    return None;
                }
                Some(Event::Select {
                    node: node_id,
                    model: node.active_model.as_ref()?.id.clone(),
                })
            }
            Err(error) => Some(Event::Failed {
                node: node_id,
                job: Some(job_id),
                error: error.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::StopReason;
    use crate::tree::{Outcome, Phase, Plan, Spawn, SpawnTarget, Step};
    use serde_json::Value;
    use std::fs::File;
    use std::io::{self, Write};

    fn options(session: PathBuf) -> AgentOptions {
        AgentOptions {
            session,
            cancel: CancellationToken::new(),
            router: Router::new(),
        }
    }
    fn task() -> Event {
        Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("task")]),
        }
    }
    struct RejectRecord {
        file: File,
        reject: fn(&Context) -> bool,
    }

    impl Write for RejectRecord {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if serde_json::from_slice::<Context>(bytes).is_ok_and(|entry| (self.reject)(&entry)) {
                return Err(io::Error::other("record write failed"));
            }
            self.file.write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    struct SyncSource {
        role: Role,
    }

    impl TaskSource for SyncSource {
        fn prepare(&self, history: &Contexts) -> Option<PreparedPrompt> {
            if history.marked_entries().next().is_some() {
                return None;
            }
            let text = String::from("resources");
            Some(if self.role.is_system() {
                PreparedPrompt::Full {
                    text,
                    sources: Default::default(),
                }
            } else {
                PreparedPrompt::Delta {
                    text,
                    changes: [("test".to_owned(), None)].into(),
                }
            })
        }

        fn router(&self) -> Arc<Router> {
            Arc::new(Router::new())
        }
    }

    #[tokio::test]
    async fn a_failed_prompt_or_merged_anchor_only_requires_resync_after_recovery() {
        for role in [Role::System, Role::User] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("session.jsonl");
            let source = Arc::new(SyncSource { role });
            let (agent, handle) = Agent::new(options(path.clone()));
            let mut agent = agent.with_source(source.clone());
            agent.log = Log::with_writer(Box::new(RejectRecord {
                file: File::create(&path).expect("create log"),
                reject: |entry| entry.has_prompt_sync(),
            }));
            let mut events = handle.subscribe();
            agent.apply(task());
            let mut faults = Vec::new();
            while let Ok(entry) = events.try_recv() {
                if matches!(entry.data, Kind::Fault { .. }) {
                    faults.push(entry);
                }
            }
            assert!(faults.iter().any(
                |e| matches!(&e.data, Kind::Fault {error} if error.contains("record write failed"))
            ));
            agent.apply(task());
            let live = agent.tree.node(1).expect("root").contexts();
            assert_eq!(live.marked_entries().count(), 1);
            let first = &live.messages()[0];
            assert_eq!(first.role, role);
            assert_eq!(first.content[0], Content::new_text("resources"));
            assert!(source.prepare(live).is_none());
            drop(agent);
            let restored = Agent::read_snapshot(&path);
            assert!(source.prepare(restored[0].contexts()).is_some());
        }
    }

    #[tokio::test]
    async fn unavailable_model_publishes_and_records_fault_before_the_nonempty_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut agent, handle) = Agent::new(options(path.clone()));
        let mut events = handle.subscribe();
        agent.apply(task());
        let records = Log::read(&path);
        let mut published = Vec::new();
        while let Ok(entry) = events.try_recv() {
            if entry.should_record() {
                published.push(entry.id);
            }
        }
        assert_eq!(
            published,
            records
                .iter()
                .map(|entry| entry.id.clone())
                .collect::<Vec<_>>()
        );
        assert!(matches!(records[2].data, Kind::Fault { .. }));
        let result = records[3].message_data().unwrap();
        assert!(result.role.is_assistant() && !result.clone().to_text().is_empty());
        assert_eq!(records[3].stop_reason(), Some(StopReason::Failed));
        let nodes = fold(records);
        assert_eq!(nodes[0].phase(), Phase::Done);
        assert_eq!(nodes[0].outcome(), Some(Outcome::Failed));
        assert_eq!(
            nodes[0].task_result().error.as_deref(),
            Some("no model can serve the node")
        );
        assert_eq!(
            nodes[0].contexts().messages(),
            agent.tree.node(1).unwrap().contexts().messages()
        );
    }

    #[tokio::test]
    async fn failed_spawn_suppresses_queued_records_and_attempts_one_fault() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut agent, handle) = Agent::new(options(path.clone()));
        agent.log = Log::with_writer(Box::new(RejectRecord {
            file: File::create(&path).unwrap(),
            reject: |entry| matches!(entry.data, Kind::Spawn { .. }),
        }));
        let mut events = handle.subscribe();
        agent.apply(task());
        assert!(agent.event_rx.try_recv().is_err());
        let rows = Log::read(&path);
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|entry| matches!(entry.data, Kind::Fault { .. }))
        );
        let mut faults = Vec::new();
        while let Ok(entry) = events.try_recv() {
            if matches!(entry.data, Kind::Fault { .. }) {
                faults.push(entry.id);
            }
        }
        assert_eq!(
            faults,
            rows.into_iter().map(|entry| entry.id).collect::<Vec<_>>()
        );
        assert_eq!(agent.tree.node(1).unwrap().phase(), Phase::Done);
        assert!(!agent.tree.restorable(1));
    }

    #[tokio::test]
    async fn losing_a_user_record_only_removes_that_task_from_recovered_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut agent, _) = Agent::new(options(path.clone()));
        agent.log = Log::with_writer(Box::new(RejectRecord {
            file: File::create(&path).unwrap(),
            reject: |entry| {
                entry.message_data().is_some_and(|msg| {
                    msg.role.is_user() && msg.content == [Content::new_text("lost")]
                })
            },
        }));
        agent.apply(task());
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("lost")]),
        });
        agent.apply(task());
        let live = agent.tree.node(1).unwrap();
        assert!(live.restorable());
        let live = live.contexts().entries();
        assert_eq!(live.len(), 6);
        let records = Log::read(&path);
        assert!(
            records
                .iter()
                .any(|r| r.id == live[3].id && r.parent_id.as_ref() == Some(&live[2].id))
        );
        let nodes = fold(records);
        assert_eq!(nodes[0].phase(), Phase::Done);
        let ids: Vec<_> = nodes[0]
            .contexts()
            .entries()
            .iter()
            .map(|r| &r.id)
            .collect();
        assert_eq!(ids, [&live[0].id, &live[1].id, &live[4].id, &live[5].id]);
    }

    #[tokio::test]
    async fn nested_launch_failures_follow_the_sibling_spawn_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut agent, _) = Agent::new(options(path.clone()));
        for effect in agent.tree.reduce(task()) {
            if let Effect::Record(context) = effect {
                assert!(agent.record(context).is_none());
            }
        }
        let ids = ["a", "b"];
        let job = agent.tree.node(1).unwrap().job().unwrap();
        agent.apply(Event::Completed {
            node: 1,
            job,
            result: Message::new(
                Role::Assistant,
                ids.map(|id| Content::new_tool_req(id, "missing-tool", None::<String>))
                    .to_vec(),
            ),
            plan: Some(Plan {
                steps: ids
                    .map(|id| {
                        Step::Spawn(Spawn {
                            tool: "missing-tool".into(),
                            options: Default::default(),
                            target: SpawnTarget::Tool {
                                call_id: id.into(),
                                params: Some(Value::Null),
                            },
                        })
                    })
                    .into(),
            }),
        });
        let records = Log::read(&path);
        assert!(matches!(records[3].data, Kind::Spawn { .. }));
        assert!(matches!(records[4].data, Kind::Spawn { .. }));
        let nodes = fold(records);
        assert_eq!(nodes.len(), 3);
        for node in nodes {
            assert_eq!(node.phase(), Phase::Done);
            assert_eq!(
                node.contexts().messages(),
                agent.tree.node(node.id()).unwrap().contexts().messages()
            );
        }
    }
}
