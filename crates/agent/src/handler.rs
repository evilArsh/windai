mod tasks;

use crate::context::{Context, Contexts, PromptChanges, PromptSources};
use crate::error::{CoreError, Result};
use crate::jobs::{JobDispatcher, TaskContext};
use crate::log::{Log, fold};
use crate::router::Router;
use crate::tools::{AgentCaller, SessionIdentity};
use crate::tree::event::{Effect, Event};
use crate::tree::{JobId, Node, NodeId, Tree};
use ::tools::Extensions;
use ai::{Content, Message, Role};
use serde_json::{Map, Value};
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

pub trait TaskSource: Send + Sync {
    fn prepare(&self, _: &Contexts) -> Option<PreparedPrompt> {
        None
    }

    fn router(self: Arc<Self>) -> Arc<Router>;
}

impl TaskSource for Router {
    fn router(self: Arc<Self>) -> Arc<Router> {
        self
    }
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

    /// Config overrides apply to the request that consumes this input.
    /// When inputs coalesce, later values override earlier keys.
    pub async fn enqueue(
        &self,
        node: Option<NodeId>,
        input: Message,
        config: Option<Map<String, Value>>,
    ) -> Result<()> {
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
        self.send(Event::Enqueue {
            node,
            input,
            config,
        })
        .await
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
    pub source: Arc<dyn TaskSource>,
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
}

impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let nodes = Self::read_snapshot(&options.session);
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let (events, _) = broadcast::channel(SUBSCRIBER_CAPACITY);
        let handle = AgentHandle {
            event_tx: event_tx.clone(),
            events: events.clone(),
            cancel: options.cancel,
        };
        let agent = Self {
            tree: Tree::restore(nodes, events, options.source),
            log: Log::open(options.session),
            event_rx,
            handle: Arc::new(handle.clone()),
            session: None,
            job: JobDispatcher::new(event_tx),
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

    pub fn read_snapshot(path: &Path) -> Vec<Node> {
        fold(Log::iter(path))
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
                        let _ = reply.send(self.tree.router());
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
            match effect {
                Effect::Record(context) => {
                    if let Err(error) = self.log.append(&context) {
                        log::warn!("cannot append session record {}: {error}", context.id);
                    }
                }
                Effect::Launch { node, config } => {
                    if let Some(failure) = self.launch(node, config) {
                        effects.extend(self.tree.reduce(failure));
                    }
                }
                Effect::Stop { node, job } => self.job.stop(node, job),
            }
        }
    }

    fn launch(&self, node_id: NodeId, config: Option<Map<String, Value>>) -> Option<Event> {
        let node = self.tree.node(node_id)?;
        let job_id = node.job()?;
        let failed = |error| Event::Failed {
            node: node_id,
            job: Some(job_id),
            error,
        };
        let Some(spawn) = node.spawn() else {
            return Some(failed("no model can serve the node".into()));
        };
        let router = self.tree.router();
        if spawn.tool.is_model() && !router.available(&spawn.tool) {
            let error = if spawn.options.approval {
                "approved model is unavailable"
            } else {
                "requested model is unavailable"
            };
            return Some(failed(error.into()));
        }
        let mut extensions = Extensions::default();
        if !spawn.tool.is_model()
            && let Some(model) = node.parent()
        {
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
            config,
            node: node_id,
            job: job_id,
            cancel: self.handle.cancel.child_token(),
            extensions,
        };
        log::debug!("[Agent Launch] {node}");

        match router.build(spawn, contexts) {
            Ok(task) => {
                self.job.dispatch(ctx, task);
                None
            }
            Err(error) => Some(failed(error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Kind, StopReason};
    use crate::tools::{CallOptions, ToolId};
    use crate::tree::{Outcome, Phase, Plan, Spawn, Step};
    use ai::{AdapterType, Model};
    use serde_json::{Value, json};
    use std::fs::File;
    use std::io::{self, Write};
    use std::sync::Mutex;

    fn options(session: PathBuf) -> AgentOptions {
        AgentOptions {
            session,
            cancel: CancellationToken::new(),
            source: Arc::new(Router::new()),
        }
    }
    fn task() -> Event {
        Event::Enqueue {
            config: None,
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

        fn router(self: Arc<Self>) -> Arc<Router> {
            Arc::new(Router::new())
        }
    }

    #[test]
    fn approval_uses_the_original_task_and_launches_the_prepared_message_once() {
        let mut tree = Tree::new(
            broadcast::channel(16).0,
            Arc::new(SyncSource { role: Role::User }),
        );
        tree.reduce(task());
        let job = tree.node(1).unwrap().job().unwrap();
        let spawn = Spawn::new(
            ToolId::model("demo", "model"),
            "call",
            json!([Content::new_text("original")]),
            CallOptions {
                approval: true,
                ..Default::default()
            },
        )
        .unwrap();
        tree.reduce(Event::Completed {
            node: 1,
            job,
            result: Kind::message(Message::new(
                Role::Assistant,
                vec![Content::new_tool_req("call", "model", Some("{}"))],
            )),
            plan: Some(Plan {
                steps: vec![Step::Spawn(spawn)],
            }),
        });
        let child = tree.node(2).unwrap();
        let recorded = &child.current_turn()[0];
        assert_eq!(recorded.prompts(), [Content::new_text("resources")]);
        assert_eq!(
            recorded.message_data().unwrap().content,
            [Content::new_text("original")]
        );
        let input = child.approval().unwrap().input.content;
        assert_eq!(input, [Content::new_text("original")]);
        assert_eq!(
            child.contexts().messages()[0].content,
            [
                Content::new_text("resources"),
                Content::new_text("original")
            ]
        );
        let prepared = child.share_contexts();
        let effects = tree.reduce(Event::Approve {
            node: 2,
            call_id: "call".into(),
        });
        assert!(matches!(
            effects.as_slice(),
            [Effect::Launch { node: 2, .. }]
        ));
        assert!(Arc::ptr_eq(
            &prepared,
            &tree.node(2).unwrap().share_contexts()
        ));
    }

    #[tokio::test]
    async fn a_failed_prompt_or_user_record_only_requires_resync_after_recovery() {
        for role in [Role::System, Role::User] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("session.jsonl");
            let source = Arc::new(SyncSource { role });
            let (mut agent, handle) = Agent::new(AgentOptions {
                source: source.clone(),
                cancel: CancellationToken::new(),
                session: path.clone(),
            });
            agent.log = Log::with_writer(Box::new(RejectRecord {
                file: File::create(&path).expect("create log"),
                reject: |entry| entry.has_prompt_sync(),
            }));
            let mut events = handle.subscribe();
            agent.apply(task());
            while let Ok(entry) = events.try_recv() {
                if let Kind::Fault { error } = entry.data {
                    assert_eq!(error, "no model can serve the node");
                }
            }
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

    #[test]
    fn a_revoked_model_fails_instead_of_rerouting_recorded_input() {
        struct Source(Mutex<Arc<Router>>);
        impl TaskSource for Source {
            fn router(self: Arc<Self>) -> Arc<Router> {
                self.0.lock().unwrap().clone()
            }
        }
        let router = |name: &str| {
            let mut router = Router::new();
            router
                .model(Model::new(
                    "demo",
                    "test_host",
                    name,
                    "",
                    AdapterType::OpenAICompletion,
                    "",
                    "test",
                ))
                .unwrap();
            Arc::new(router)
        };
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(Source(Mutex::new(router("first"))));
        let (mut agent, _) = Agent::new(AgentOptions {
            session: dir.path().join("session.jsonl"),
            cancel: CancellationToken::new(),
            source: source.clone(),
        });
        agent.tree.reduce(task());
        *source.0.lock().unwrap() = router("second");
        let failure = agent.launch(1, None).unwrap();
        assert!(
            matches!(&failure, Event::Failed { error, .. } if error == "requested model is unavailable")
        );
        agent.apply(failure);
        agent.tree.reduce(task());
        let history = agent.tree.node(1).unwrap().contexts().entries();
        assert_eq!(history[0].model().unwrap().name, "first");
        assert!(history[1].model().is_none());
        assert_eq!(history[2].model().unwrap().name, "second");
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
    async fn failed_spawn_write_does_not_affect_later_records_or_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut agent, handle) = Agent::new(options(path.clone()));
        agent.log = Log::with_writer(Box::new(RejectRecord {
            file: File::create(&path).unwrap(),
            reject: |entry| matches!(entry.data, Kind::Spawn { .. }),
        }));
        let mut events = handle.subscribe();
        agent.apply(task());
        let root = agent.tree.node(1).unwrap();
        assert_eq!(root.phase(), Phase::Done);
        let rows = Log::read(&path);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, root.contexts().entries()[0].id);
        assert!(
            matches!(&rows[1].data, Kind::Fault { error } if error == "no model can serve the node")
        );
        assert_eq!(rows[2].id, root.turn_output().unwrap().id);
        let mut faults = Vec::new();
        while let Ok(entry) = events.try_recv() {
            if matches!(entry.data, Kind::Fault { .. }) {
                faults.push(entry.id);
            }
        }
        assert_eq!(faults, [rows[1].id.clone()]);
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
            config: None,
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("lost")]),
        });
        agent.apply(task());
        let live = agent.tree.node(1).unwrap();
        let live = live.contexts().entries();
        assert_eq!(live.len(), 6);
        let records = Log::read(&path);
        assert!(
            records
                .iter()
                .any(|r| r.id == live[3].id && r.turn_id == live[2].turn_id)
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
                agent.log.append(&context).unwrap();
            }
        }
        let ids = ["a", "b"];
        let job = agent.tree.node(1).unwrap().job().unwrap();
        agent.apply(Event::Completed {
            job,
            node: 1,
            result: Kind::message(Message::new(
                Role::Assistant,
                ids.map(|id| Content::new_tool_req(id, "missing-tool", None::<String>))
                    .to_vec(),
            )),
            plan: Some(Plan {
                steps: ids
                    .map(|id| {
                        Step::Spawn(
                            Spawn::new(
                                ToolId::new("missing", "demo", "test", "missing-tool"),
                                id,
                                Value::Null,
                                Default::default(),
                            )
                            .unwrap(),
                        )
                    })
                    .into(),
            }),
        });
        let records = Log::read(&path);
        assert!(matches!(records[3].data, Kind::Spawn { .. }));
        assert!(records[4].message_data().unwrap().role.is_tool());
        assert!(matches!(records[5].data, Kind::Spawn { .. }));
        assert!(records[6].message_data().unwrap().role.is_tool());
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
