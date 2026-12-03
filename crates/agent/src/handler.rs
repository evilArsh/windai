use crate::error::{CoreError, Result};
use crate::jobs::{JobDispatcher, TaskContext};
use crate::router::Router;
use crate::tree::event::{Effect, Event, TreeEvent};
use crate::tree::{JobId, Node, NodeId, Tree};
use ai::{Content, Message};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// 事件循环最多积压的事件数
const EVENT_CAPACITY: usize = 1024;

/// 订阅者最多滞留的事件数
const SUBSCRIBER_CAPACITY: usize = 256;

/// 控制指令最多积压的数量
const COMMAND_CAPACITY: usize = 16;

type Ack = oneshot::Sender<Result<()>>;

/// Agent 级指令, 不经过树的事件处理
enum Command {
    /// 覆盖全部节点
    Restore(Vec<Node>),
}

#[derive(Clone)]
pub struct AgentHandle {
    event_tx: mpsc::Sender<Event>,
    command_tx: mpsc::Sender<(Command, Ack)>,
    // 对外事件广播给订阅者
    tree_tx: broadcast::Sender<TreeEvent>,
    cancel: CancellationToken,
}

impl AgentHandle {
    pub fn subscribe(&self) -> broadcast::Receiver<TreeEvent> {
        self.tree_tx.subscribe()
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

    pub async fn cancel(&self, node: NodeId) -> Result<()> {
        self.event_tx
            .send(Event::Abort { node })
            .await
            .map_err(|_| CoreError::Closed)
    }

    /// 仅当树静止时覆盖全部节点
    pub async fn restore(&self, nodes: Vec<Node>) -> Result<()> {
        self.send_command(Command::Restore(nodes)).await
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

    async fn send_command(&self, command: Command) -> Result<()> {
        let (reply, ack) = oneshot::channel();
        self.command_tx
            .send((command, reply))
            .await
            .map_err(|_| CoreError::Closed)?;
        ack.await.map_err(|_| CoreError::Closed)?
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
}

pub struct Agent {
    tree: Tree,
    event_rx: mpsc::Receiver<Event>,
    command_rx: mpsc::Receiver<(Command, Ack)>,
    tree_tx: broadcast::Sender<TreeEvent>,
    cancel: CancellationToken,
    job: JobDispatcher,
    router: Arc<Router>,
}

impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let (command_tx, command_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (tree_tx, _) = broadcast::channel(SUBSCRIBER_CAPACITY);
        let handle = AgentHandle {
            event_tx: event_tx.clone(),
            command_tx,
            tree_tx: tree_tx.clone(),
            cancel: options.cancel.clone(),
        };

        let agent = Self {
            tree: Tree::new(),
            event_rx,
            command_rx,
            tree_tx,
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
                Some((command, reply)) = self.command_rx.recv() => {
                    let result = self.handle_command(command);
                    let _ = reply.send(result);
                }
                event = self.event_rx.recv() => match event {
                    Some(event) => {
                        self.apply(event);
                    }
                    None => break,
                },
            }
        }
        self.job.shutdown();
    }

    fn handle_command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Restore(nodes) => {
                if !self.tree.is_quiescent() {
                    return Err(CoreError::Denied("tree is not quiescent".to_string()));
                }
                self.tree.restore(nodes);
                for node in self.tree.all_node_ids() {
                    self.apply(Event::Recovered { node });
                }
                Ok(())
            }
        }
    }

    fn apply(&mut self, event: Event) {
        let mut stack = vec![self.tree.reduce(event).into_iter()];
        while let Some(effects) = stack.last_mut() {
            let Some(effect) = effects.next() else {
                stack.pop();
                continue;
            };
            let events = self.execute(effect);
            for event in events.into_iter().rev() {
                stack.push(self.tree.reduce(event).into_iter());
            }
        }
    }

    fn execute(&mut self, effect: Effect) -> Vec<Event> {
        match effect {
            Effect::Publish(event) => {
                self.publish(event);
                Vec::new()
            }
            Effect::Launch { node } => self.launch(node),
            Effect::Stop { node, job } => {
                self.job.stop(node, job);
                Vec::new()
            }
        }
    }

    fn launch(&mut self, node_id: NodeId) -> Vec<Event> {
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

        let tool = match node.tool() {
            Some(tool) => tool,
            None => {
                let Some(tool) = self.router.pick_model_tool() else {
                    return failed(node_id, Some(job_id), "no model can serve the node");
                };
                if let Some(node) = self.tree.node_mut(node_id) {
                    node.set_tool(Some(tool));
                }
                let Some(tool) = self.tree.node(node_id).and_then(Node::tool) else {
                    return vec![];
                };
                tool
            }
        };

        // // 注入skills,prompts
        // // todo: 移出 event loop
        // let opening = self
        //     .tree
        //     .node(node_id)
        //     .and_then(|node| self.router.system_message(node));
        // if let Some(message) = opening
        //     && let Some(node) = self.tree.node_mut(node_id)
        // {
        //     node.push_context(message);
        // }

        let Some(node) = self.tree.node(node_id) else {
            return vec![];
        };
        let ctx = TaskContext {
            node: node_id,
            job: job_id,
            cancel: self.cancel.child_token(),
        };
        log::debug!("[Agent Launch] {}", node);

        match self.router.build(
            tool,
            node.call_id(),
            node.call_params(),
            node.task_pending(),
            node.contexts(),
        ) {
            Ok(task) => {
                self.job.dispatch(ctx, task);
                vec![]
            }
            Err(error) => failed(node_id, Some(job_id), error.to_string()),
        }
    }

    fn publish(&self, event: TreeEvent) {
        if self.tree_tx.receiver_count() > 0
            && let TreeEvent::PhaseChanged { node, to, .. } = &event
            && to.is_terminal()
            && let Some(content) = self.tree.node(*node).and_then(Node::output)
        {
            self.notify(TreeEvent::Done {
                node: *node,
                content: content.clone(),
            });
        }
        self.notify(event);
    }

    fn notify(&self, event: TreeEvent) {
        let _ = self.tree_tx.send(event);
    }
}

fn failed(node: NodeId, job: Option<JobId>, error: impl Into<String>) -> Vec<Event> {
    vec![Event::Failed {
        node,
        job,
        error: error.into(),
    }]
}
