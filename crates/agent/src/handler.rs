use crate::context::{Context, Kind};
use crate::error::{CoreError, Result};
use crate::jobs::{JobDispatcher, TaskContext};
use crate::log::{Log, fold};
use crate::router::Router;
use crate::tree::event::{Effect, Event};
use crate::tree::{NodeId, Spawn, Tree};
use ai::{Content, Message, Role};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

/// Maximum number of events the event loop can backlog
const EVENT_CAPACITY: usize = 1024;

/// Maximum number of log entries a subscriber can lag behind
const SUBSCRIBER_CAPACITY: usize = 256;

#[derive(Clone)]
pub struct AgentHandle {
    event_tx: mpsc::Sender<Event>,
    events: broadcast::Sender<Context>,
    cancel: CancellationToken,
}

impl AgentHandle {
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
        self.event_tx
            .send(Event::Enqueue { node, input })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub async fn append_prompt(&self, node: Option<NodeId>, prompt: Message) -> Result<()> {
        if !matches!(prompt.role, Role::User | Role::System) {
            return Err(CoreError::Denied("expected a user or system prompt".into()));
        }
        self.event_tx
            .send(Event::AppendPrompt { node, prompt })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub async fn cancel(&self, node: NodeId) -> Result<()> {
        self.event_tx
            .send(Event::Abort { node })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub async fn approve(&self, node: NodeId, call_id: impl Into<String>) -> Result<()> {
        self.event_tx
            .send(Event::Approve {
                node,
                call_id: call_id.into(),
            })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub async fn deny(
        &self,
        node: NodeId,
        call_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<()> {
        self.event_tx
            .send(Event::Deny {
                node,
                call_id: call_id.into(),
                reason: reason.into(),
            })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
    }

    pub fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled()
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
    event_tx: mpsc::Sender<Event>,
    pending_failures: HashSet<NodeId>,
    event_rx: mpsc::Receiver<Event>,
    cancel: CancellationToken,
    job: JobDispatcher,
    router: Arc<Router>,
}

impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let (events, _) = broadcast::channel(SUBSCRIBER_CAPACITY);
        let handle = AgentHandle {
            event_tx: event_tx.clone(),
            events: events.clone(),
            cancel: options.cancel.clone(),
        };
        let agent = Self {
            tree: Tree::restore(fold(Log::read(&options.session)), events),
            log: Log::open(options.session),
            pending_failures: HashSet::new(),
            event_tx: event_tx.clone(),
            event_rx,
            cancel: options.cancel,
            job: JobDispatcher::new(event_tx),
            router: Arc::new(options.router),
        };
        (agent, handle)
    }

    pub fn start(options: AgentOptions) -> AgentHandle {
        let (agent, handle) = Self::new(options);
        tokio::spawn(agent.run());
        handle
    }

    pub async fn run(mut self) {
        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                event = self.event_rx.recv() => match event {
                    Some(event) => self.apply(event),
                    None => break,
                },
            }
        }
        self.apply(Event::Shutdown);
        self.job.shutdown();
    }

    fn apply(&mut self, event: Event) {
        if let Event::RecordFailed { context, .. } = &event
            && matches!(context.data, Kind::Spawn { .. } | Kind::Fork { .. })
        {
            self.pending_failures.remove(&context.node);
        }
        let mut effects = VecDeque::from(self.tree.reduce(event));
        while let Some(effect) = effects.pop_front() {
            match effect {
                Effect::Record(context) => self.record(context),
                Effect::Select { node } => {
                    let event = match self.router.pick_model_tool() {
                        Some(tool) => Event::Select { node, tool },
                        None => Event::Failed {
                            node,
                            job: None,
                            error: "no model can serve the node".into(),
                        },
                    };
                    effects.extend(self.tree.reduce(event));
                }
                Effect::Launch { node, params } => {
                    if let Some(event) = self.launch(node, params) {
                        effects.extend(self.tree.reduce(event));
                    }
                }
                Effect::Stop { node, job } => self.job.stop(node, job),
            }
        }
    }

    fn record(&mut self, context: Context) {
        debug_assert!(
            !context.is_request_context()
                || self.tree.node(context.node).is_some_and(|node| node
                    .contexts()
                    .entries()
                    .iter()
                    .any(|entry| entry.id == context.id)),
            "record a request after adding it to the node"
        );
        if !matches!(context.data, Kind::Fault { .. })
            && self
                .tree
                .ancestors(context.node)
                .any(|node| self.pending_failures.contains(&node.id()))
        {
            return;
        }
        if let Err(error) = self.log.append(&context) {
            if matches!(context.data, Kind::Spawn { .. } | Kind::Fork { .. }) {
                self.pending_failures.insert(context.node);
            }
            let event = Event::RecordFailed {
                context,
                error: error.to_string(),
            };
            if let Err(mpsc::error::TrySendError::Full(event)) = self.event_tx.try_send(event) {
                let tx = self.event_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(event).await;
                });
            }
        }
    }

    fn launch(&mut self, node_id: NodeId, params: Option<Value>) -> Option<Event> {
        let node = self.tree.node(node_id)?;
        let job_id = node.job()?;
        let tool = node.spawn()?.tool();
        let ctx = TaskContext {
            node: node_id,
            job: job_id,
            cancel: self.cancel.child_token(),
        };
        log::debug!("[Agent Launch] {node}");

        let call_id = node.spawn().and_then(Spawn::call_id);
        match self
            .router
            .build(tool, call_id, params.as_ref(), node.share_contexts())
        {
            Ok(task) => {
                self.job.dispatch(ctx, task);
                None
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
    use crate::tree::{Phase, Plan, Step, ToolCall};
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
        assert_eq!(records[3].stop_reason(), Some(StopReason::End));
        let nodes = fold(records);
        assert_eq!(nodes[0].phase(), Phase::Done);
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
        let failure = agent.event_rx.try_recv().unwrap();
        agent.apply(failure);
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
        let failure = agent.event_rx.try_recv().unwrap();
        assert!(
            matches!(&failure, Event::RecordFailed { context, .. } if context.message_data().unwrap().role.is_user())
        );
        agent.apply(failure);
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
                agent.record(context);
            }
        }
        agent.tree.reduce(Event::Select {
            node: 1,
            tool: "missing-model".into(),
        });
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
                        Step::Spawn(Spawn::ToolCall(ToolCall {
                            call_id: id.into(),
                            tool: "missing-tool".into(),
                            call_params: Some(Value::Null),
                            ..Default::default()
                        }))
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
