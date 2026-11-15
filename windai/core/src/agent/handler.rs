use super::Deliver;
use super::events::{
    AgentPersistFailed, AgentSealed, AgentSpawn, AgentStatus, CORE_AGENT_PERSIST_FAILED,
    CORE_AGENT_SEALED, CORE_AGENT_SPAWN, CORE_AGENT_STATUS,
};
use super::jobs::{JobRequest, Jobs};
use super::tree::event::{Effect, Event};
use super::tree::phase::CancelOrigin;
use super::tree::view::TreeEvent;
use super::tree::{NodeId, Phase, Tree};
use crate::agent::Runner;
use crate::error::{CoreError, Result};
use crate::llm::domain::{LlmSpec, WaitAnswer};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use wind_event::{DispatchCx, Dispatcher, Origin, Scope, Source};
use wind_storage::Storage;

/// 事件循环最多积压的事件数
const EVENT_CAPACITY: usize = 1024;

const OBSERVE_BUDGET: Duration = Duration::from_millis(50);

/// 树节点快照
#[derive(Debug, Clone)]
pub struct NodeSnapshot {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub phase: Phase,
    pub detached: bool,
    pub pending: Vec<LlmSpec>,
}

/// Agent 对外 hub 句柄
#[derive(Clone)]
pub struct AgentHandle {
    tx: mpsc::Sender<Command>,
    cancel: CancellationToken,
}

impl AgentHandle {
    pub async fn spawn(
        &self,
        id: NodeId,
        parent: Option<NodeId>,
        spec: LlmSpec,
        detached: bool,
    ) -> Result<()> {
        self.send(Event::Spawn {
            id,
            parent,
            spec,
            detached,
        })
        .await
    }

    pub async fn enqueue(&self, node: NodeId, spec: LlmSpec) -> Result<()> {
        self.send(Event::Enqueue { node, spec }).await
    }

    pub async fn resume(&self, node: NodeId, input: WaitAnswer) -> Result<()> {
        self.send(Event::Resume { node, input }).await
    }

    pub async fn cancel(&self, root: NodeId, origin: CancelOrigin) -> Result<()> {
        self.send(Event::CancelRequest { root, origin }).await
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
    }

    pub fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub async fn wait_stopped(&self) {
        self.cancel.cancelled().await;
    }

    async fn send(&self, event: Event) -> Result<()> {
        let (applied, receipt) = oneshot::channel();
        self.tx
            .send(Command {
                event,
                applied: Some(applied),
            })
            .await
            .map_err(|_| CoreError::Closed)?;
        receipt.await.map_err(|_| CoreError::Closed)
    }
}

pub(super) struct Command {
    pub event: Event,
    pub applied: Option<oneshot::Sender<()>>,
}

pub struct AgentOptions {
    pub topic_id: i64,
    pub storage: Storage,
    pub dispatcher: Arc<Dispatcher>,
    pub runner: Arc<dyn Runner>,
    pub delivery: Option<Arc<dyn Deliver>>,
    pub restored: Vec<NodeSnapshot>,
    pub cancel: CancellationToken,
}

pub struct Agent {
    topic_id: i64,
    storage: Storage,
    dispatcher: Arc<Dispatcher>,
    delivery: Option<Arc<dyn Deliver>>,
    tree: Tree,
    jobs: Jobs,
    deferred: VecDeque<Event>,
    event_rx: mpsc::Receiver<Command>,
    cancel: CancellationToken,
}

impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let (tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let handle = AgentHandle {
            tx: tx.clone(),
            cancel: options.cancel.clone(),
        };
        let jobs = Jobs::new(options.runner, tx);
        let mut tree = Tree::new();
        for node in options.restored {
            tree.restore_node(
                node.id,
                node.parent,
                node.children,
                node.phase,
                node.detached,
                node.pending,
            );
        }
        let agent = Self {
            topic_id: options.topic_id,
            storage: options.storage,
            dispatcher: options.dispatcher,
            delivery: options.delivery,
            tree,
            jobs,
            deferred: VecDeque::new(),
            event_rx,
            cancel: options.cancel,
        };
        (agent, handle)
    }

    pub fn start(options: AgentOptions) -> AgentHandle {
        let (agent, handle) = Self::new(options);
        tokio::spawn(agent.run());
        handle
    }

    pub async fn run(mut self) {
        let restored = self.tree.all_node_ids();
        for node in restored {
            self.apply(Event::Recovered { node }).await;
        }
        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                event = self.event_rx.recv() => match event {
                    Some(command) => {
                        self.apply(command.event).await;
                        if let Some(applied) = command.applied {
                            let _ = applied.send(());
                        }
                    },
                    None => break,
                },
            }
        }
        self.jobs.shutdown();
    }

    async fn apply(&mut self, event: Event) {
        self.deferred.push_back(event);
        while let Some(event) = self.deferred.pop_front() {
            for effect in self.tree.reduce(event) {
                self.execute(effect).await;
            }
        }
    }

    async fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::Publish(event) => self.notify(&event),
            Effect::Persist { node } => self.persist(node).await,
            Effect::Launch { node, job, input } => {
                self.jobs.launch(JobRequest { node, job, input });
            }
            Effect::Stop { node, job } => self.jobs.stop(node, job),
            Effect::Deliver { node } => self.deliver(node).await,
        }
    }

    async fn deliver(&mut self, node: NodeId) {
        let parent = self.tree.node(node).and_then(|current| current.parent);
        let outcome = match parent {
            Some(parent) => match self.delivery.as_ref() {
                Some(delivery) => delivery.deliver(node, parent).await,
                None => Ok(None),
            },
            None => Ok(None),
        };
        match outcome {
            Ok(Some(delivery)) => {
                self.deferred.push_back(Event::Enqueue {
                    node: delivery.node,
                    spec: delivery.spec,
                });
                self.deferred.push_back(Event::Deliver { node });
            }
            Ok(None) => self.deferred.push_back(Event::Deliver { node }),
            Err(error) => log::error!("[agent] delivery for {node} failed: {error}"),
        }
    }

    async fn persist(&self, node: NodeId) {
        let Some(phase) = self.tree.phase(node).copied() else {
            log::warn!("[agent] persist for unknown node ignored: {node}");
            return;
        };
        let phase = phase.as_str();
        if let Err(error) = self.storage.update_instance_phase(node, phase).await {
            log::error!("[agent] persist failed for node {node}: {error}");
            self.dispatcher.notify(
                &CORE_AGENT_PERSIST_FAILED,
                &observe_cx(self.topic_id, node),
                AgentPersistFailed {
                    topic_id: self.topic_id,
                    instance_id: node,
                    phase: phase.to_owned(),
                    error: error.to_string(),
                },
            );
        }
    }

    fn notify(&self, event: &TreeEvent) {
        match event {
            TreeEvent::NodeCreated { node, parent } => self.dispatcher.notify(
                &CORE_AGENT_SPAWN,
                &observe_cx(self.topic_id, *node),
                AgentSpawn {
                    instance_id: *node,
                    parent_id: *parent,
                    detached: self.tree.is_detached(*node),
                },
            ),
            TreeEvent::PhaseChanged { node, to, detail } => {
                self.dispatcher.notify(
                    &CORE_AGENT_STATUS,
                    &observe_cx(self.topic_id, *node),
                    AgentStatus {
                        instance_id: *node,
                        phase: to.as_str().to_owned(),
                        detail: detail.clone(),
                    },
                );
            }
            TreeEvent::Sealed { root } => self.dispatcher.notify(
                &CORE_AGENT_SEALED,
                &observe_cx(self.topic_id, *root),
                AgentSealed { instance_id: *root },
            ),
        }
    }
}

#[inline]
fn observe_cx(topic_id: i64, node_id: NodeId) -> DispatchCx {
    DispatchCx::root(
        Origin::Internal,
        Scope::Topic {
            topic_id,
            instance_id: node_id,
        },
        Source::core("agent"),
        OBSERVE_BUDGET,
    )
}
