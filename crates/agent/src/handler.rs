use crate::context::Context;
use crate::error::{CoreError, Result};
use crate::jobs::{JobDispatcher, TaskContext};
use crate::router::Router;
use crate::tree::event::{Effect, Event};
use crate::tree::{JobId, NodeId, Spawn, Tree};
use ai::{Content, Message};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

/// 事件循环最多积压的事件数
const EVENT_CAPACITY: usize = 1024;

/// 订阅者最多滞留的日志数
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
    /// 会话 jsonl 路径
    pub session: PathBuf,
}

pub struct Agent {
    tree: Tree,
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
            tree: Tree::open(&options.session, events),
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

    async fn run(mut self) {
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
        self.job.shutdown();
    }

    fn apply(&mut self, event: Event) {
        let mut stack = vec![self.tree.reduce(event).into_iter()];
        while let Some(effects) = stack.last_mut() {
            let Some(effect) = effects.next() else {
                stack.pop();
                continue;
            };
            match effect {
                Effect::Launch { node, params } => {
                    for event in self.launch(node, params) {
                        stack.push(self.tree.reduce(event).into_iter());
                    }
                }
                Effect::Stop { node, job } => self.job.stop(node, job),
            }
        }
    }

    fn launch(&mut self, node_id: NodeId, params: Option<Value>) -> Vec<Event> {
        let Some(node) = self.tree.node(node_id) else {
            log::error!("Launch failed, node {node_id} not found");
            return vec![];
        };
        let Some(job_id) = node.job() else {
            return failed(
                node_id,
                None,
                format!("Launch failed, job_id of {node_id} not found"),
            );
        };

        let tool = match node.spawn().map(Spawn::tool) {
            Some(tool) => tool.to_owned(),
            None => {
                let Some(tool) = self.router.pick_model_tool() else {
                    return failed(node_id, Some(job_id), "no model can serve the node");
                };
                self.tree.select(node_id, tool.clone());
                tool
            }
        };

        let Some(node) = self.tree.node(node_id) else {
            return vec![];
        };
        let ctx = TaskContext {
            node: node_id,
            job: job_id,
            cancel: self.cancel.child_token(),
        };
        log::debug!("[Agent Launch] {node}");

        let call_id = node.spawn().and_then(Spawn::call_id);
        match self
            .router
            .build(&tool, call_id, params.as_ref(), node.share_contexts())
        {
            Ok(task) => {
                self.job.dispatch(ctx, task);
                vec![]
            }
            Err(error) => failed(node_id, Some(job_id), error.to_string()),
        }
    }
}

fn failed(node: NodeId, job: Option<JobId>, error: impl Into<String>) -> Vec<Event> {
    vec![Event::Failed {
        node,
        job,
        error: error.into(),
    }]
}
