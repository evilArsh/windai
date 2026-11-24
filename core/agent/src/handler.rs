use crate::error::{CoreError, Result};
use crate::jobs::{Jobs, TaskContext};
use crate::router::{Route, Router};
use crate::tree::event::{Effect, Event, TreeEvent};
use crate::tree::{Node, NodeId, Tree};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use wind_ai::Message;

/// 事件循环最多积压的事件数
const EVENT_CAPACITY: usize = 1024;

/// 订阅者最多滞留的事件数
const SUBSCRIBER_CAPACITY: usize = 256;

#[derive(Clone)]
pub struct AgentHandle {
    event_tx: mpsc::Sender<Event>,
    // 对外事件广播给订阅者
    tree_tx: broadcast::Sender<TreeEvent>,
    cancel: CancellationToken,
}

impl AgentHandle {
    pub fn subscribe(&self) -> broadcast::Receiver<TreeEvent> {
        self.tree_tx.subscribe()
    }

    pub async fn enqueue(&self, node: Option<NodeId>, input: Message) -> Result<()> {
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

    pub fn shutdown(&self) {
        self.cancel.cancel();
    }

    pub fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

pub struct AgentOptions {
    pub cancel: CancellationToken,
    pub restored: Option<Vec<Node>>,
    pub entries: Vec<Route>,
}

pub struct Agent {
    tree: Tree,
    event_rx: mpsc::Receiver<Event>,
    tree_tx: broadcast::Sender<TreeEvent>,
    cancel: CancellationToken,
    jobs: Jobs,
    router: Router,
}
impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let (tree_tx, _) = broadcast::channel(SUBSCRIBER_CAPACITY);
        let handle = AgentHandle {
            event_tx: event_tx.clone(),
            tree_tx: tree_tx.clone(),
            cancel: options.cancel.clone(),
        };
        let mut router = Router::new();
        router.register_route(options.entries);

        let mut tree = Tree::new();
        let jobs = Jobs::new(event_tx);

        if let Some(nodes) = options.restored {
            for node in nodes {
                tree.restore_node(node);
            }
        }

        let agent = Self {
            tree,
            event_rx,
            tree_tx,
            cancel: options.cancel,
            jobs,
            router,
        };

        (agent, handle)
    }

    pub fn start(options: AgentOptions) -> AgentHandle {
        let (agent, handle) = Self::new(options);
        tokio::spawn(agent.run());
        handle
    }

    async fn run(mut self) {
        let restored = self.tree.all_node_ids();
        for node in restored {
            self.apply(Event::Recovered { node }).await;
        }
        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                event = self.event_rx.recv() => match event {
                    Some(event) => {
                        self.apply(event).await;
                    },
                    None => break,
                },
            }
        }
        self.jobs.shutdown();
    }

    async fn apply(&mut self, event: Event) {
        let mut stack = vec![self.tree.reduce(event, &self.router).into_iter()];
        while let Some(effects) = stack.last_mut() {
            let Some(effect) = effects.next() else {
                stack.pop();
                continue;
            };
            let events = self.execute(effect).await;
            for event in events.into_iter().rev() {
                stack.push(self.tree.reduce(event, &self.router).into_iter());
            }
        }
    }

    async fn execute(&mut self, effect: Effect) -> Vec<Event> {
        match effect {
            Effect::Publish(event) => {
                self.notify(event);
                Vec::new()
            }
            Effect::Launch { node } => self.launch(node).await,
            Effect::Stop { node, job } => {
                self.jobs.stop(node, job);
                Vec::new()
            }
        }
    }

    async fn launch(&mut self, node_id: NodeId) -> Vec<Event> {
        let Some(node) = self.tree.node(node_id) else {
            log::error!("Launch failed, node {node_id} not found");
            return vec![];
        };
        let Some(job_id) = node.job else {
            return vec![Event::Failed {
                node: node_id,
                job: None,
                error: format!("Launch failed, job_id of {node_id} not found"),
            }];
        };
        let input = node.task_pending.clone();
        let route = node.route.clone();
        let ctx = TaskContext {
            node: node_id,
            job: job_id,
            cancel: self.cancel.child_token(),
        };

        // input 消息进入上下文.
        // input 消息类型
        // 1. llm 请求 [Content::ToolCallReq, Content::ToolCallRes]
        // 2. 独立的 [Content::ToolCallReq], 一次只能有一次工具调用,Tree必须确保独立分发给多个子节点
        let mut contexts = node.contexts.clone();
        contexts.extend(input.clone());
        match self.router.build(route.as_deref(), &contexts, input).await {
            Ok(task) => {
                self.jobs.launch(ctx, task);
                vec![]
            }
            Err(error) => {
                vec![Event::Failed {
                    node: node_id,
                    job: Some(job_id),
                    error: error.to_string(),
                }]
            }
        }
    }

    fn notify(&self, event: TreeEvent) {
        let _ = self.tree_tx.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wind_ai::{Content, Role};

    #[tokio::test]
    async fn a_subscriber_receives_the_published_events() {
        let (mut agent, handle) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
            restored: None,
            entries: Vec::new(),
        });
        let mut events = handle.subscribe();
        agent
            .apply(Event::Enqueue {
                node: None,
                input: Message::new(Role::User, vec![Content::new_text("hi")]),
            })
            .await;
        assert!(matches!(
            events.try_recv(),
            Ok(TreeEvent::NodeCreated { parent: None, .. })
        ));
        assert!(events.try_recv().is_ok());
    }

    #[tokio::test]
    async fn launch_preserves_active_input_until_completion_even_when_build_fails() {
        let (mut agent, _) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
            restored: None,
            entries: Vec::new(),
        });
        let input = Message::new(Role::User, vec![Content::new_file_source("input.pdf")]);
        agent.tree.reduce(
            Event::Enqueue {
                node: None,
                input: input.clone(),
            },
            &agent.router,
        );
        let root = agent.tree.root().unwrap();
        let events = agent.launch(root).await;
        assert_eq!(events.len(), 1);
        let node = agent.tree.node(root).unwrap();
        assert!(node.contexts.is_empty());
        assert_eq!(node.task_pending, vec![input.clone()]);
        assert!(node.pending.is_empty());
        for event in events {
            agent.apply(event).await;
        }
        let node = agent.tree.node(root).unwrap();
        assert!(node.task_pending.is_empty());
        assert_eq!(node.contexts[0], input);
        assert_eq!(node.contexts.len(), 2);
    }
}
