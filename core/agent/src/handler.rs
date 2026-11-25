use crate::error::{CoreError, Result};
use crate::jobs::{Jobs, TaskContext};
use crate::router::{Route, Router};
use crate::tool::McpCaller;
use crate::tree::event::{Effect, Event, TreeEvent};
use crate::tree::{Node, NodeId, Tree};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use wind_ai::Message;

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
    /// 覆盖全部路由
    RegisterRoutes(Vec<Route>),
    /// 替换 MCP 调用方
    RegisterMcp(Arc<dyn McpCaller>),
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

    /// 仅当树静止时覆盖全部路由
    pub async fn register_routes(&self, routes: Vec<Route>) -> Result<()> {
        self.send_command(Command::RegisterRoutes(routes)).await
    }

    /// 仅当树静止时替换 MCP 调用方
    pub async fn register_mcp(&self, caller: Arc<dyn McpCaller>) -> Result<()> {
        self.send_command(Command::RegisterMcp(caller)).await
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
}

pub struct Agent {
    tree: Tree,
    event_rx: mpsc::Receiver<Event>,
    command_rx: mpsc::Receiver<(Command, Ack)>,
    tree_tx: broadcast::Sender<TreeEvent>,
    cancel: CancellationToken,
    jobs: Jobs,
    router: Router,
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
            jobs: Jobs::new(event_tx),
            router: Router::new(),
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
                    let result = self.handle_command(command).await;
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
        self.jobs.shutdown();
    }

    async fn handle_command(&mut self, command: Command) -> Result<()> {
        if !self.tree.is_quiescent() {
            return Err(CoreError::Denied("tree is not quiescent".to_string()));
        }
        match command {
            Command::Restore(nodes) => {
                self.tree.restore(nodes);
                for node in self.tree.all_node_ids() {
                    self.apply(Event::Recovered { node });
                }
                Ok(())
            }
            Command::RegisterRoutes(routes) => {
                self.router.replace_routes(routes);
                Ok(())
            }
            Command::RegisterMcp(caller) => {
                self.router.register_mcp(caller);
                Ok(())
            }
        }
    }

    fn apply(&mut self, event: Event) {
        let mut stack = vec![self.tree.reduce(event, &self.router).into_iter()];
        while let Some(effects) = stack.last_mut() {
            let Some(effect) = effects.next() else {
                stack.pop();
                continue;
            };
            let events = self.execute(effect);
            for event in events.into_iter().rev() {
                stack.push(self.tree.reduce(event, &self.router).into_iter());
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
                self.jobs.stop(node, job);
                Vec::new()
            }
        }
    }

    fn launch(&mut self, node_id: NodeId) -> Vec<Event> {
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
        match self.router.build(route.as_deref(), contexts, input) {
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

    /// 终态相位先广播 Done，携带节点归档的输出；没有订阅者时不复制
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Spec;
    use crate::tree::Phase;
    use serde_json::Value;
    use wind_ai::{AdapterType, Content, Model, Role};

    #[tokio::test]
    async fn a_subscriber_receives_the_published_events() {
        let (mut agent, handle) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
        });
        let mut events = handle.subscribe();
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        assert!(matches!(
            events.try_recv(),
            Ok(TreeEvent::NodeCreated { parent: None, .. })
        ));
        assert!(events.try_recv().is_ok());
    }

    #[tokio::test]
    async fn a_terminal_phase_change_is_preceded_by_done_carrying_the_output() {
        let (mut agent, handle) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
        });
        let mut events = handle.subscribe();
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            seen.push(event);
        }
        // 根节点没有路由, 任务构建失败, 直接进入 Failed 并静止
        let root = agent.tree.root().unwrap();
        let failed = seen
            .iter()
            .position(|event| {
                matches!(event, TreeEvent::PhaseChanged { node, to: Phase::Failed, .. } if *node == root)
            })
            .expect("receive the terminal phase change");
        assert!(
            matches!(&seen[failed - 1], TreeEvent::Done { node, content }
            if *node == root && content.clone().to_text() == "internal error: no route found")
        );
        assert_eq!(
            seen.iter()
                .filter(|event| matches!(event, TreeEvent::Done { .. }))
                .count(),
            1
        );
        assert!(matches!(seen.last(), Some(TreeEvent::Sealed { .. })));
    }

    #[tokio::test]
    async fn launch_preserves_active_input_until_completion_even_when_build_fails() {
        let (mut agent, _) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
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
        let events = agent.launch(root);
        assert_eq!(events.len(), 1);
        let node = agent.tree.node(root).unwrap();
        assert!(node.contexts.is_empty());
        assert_eq!(node.task_pending, vec![input.clone()]);
        assert!(node.pending.is_empty());
        for event in events {
            agent.apply(event);
        }
        let node = agent.tree.node(root).unwrap();
        assert!(node.task_pending.is_empty());
        assert_eq!(node.contexts[0], input);
        assert_eq!(node.contexts.len(), 2);
    }

    #[tokio::test]
    async fn restore_replaces_every_node_and_replays_recovery() {
        let (mut agent, _) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
        });
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let created = agent.tree.root().unwrap();
        assert_eq!(agent.tree.node(created).unwrap().phase, Phase::Failed);

        let mut running = node(7, Phase::Running);
        running.task_pending = vec![Message::new(Role::User, vec![Content::new_text("work")])];
        agent
            .handle_command(Command::Restore(vec![node(3, Phase::Suspended), running]))
            .await
            .expect("restore the nodes");

        assert!(agent.tree.node(created).is_none());
        assert_eq!(agent.tree.nodes().count(), 2);
        assert_eq!(agent.tree.root(), Some(3));
        assert_eq!(agent.tree.node(3).unwrap().phase, Phase::Suspended);
        let recovered = agent.tree.node(7).unwrap();
        assert_eq!(recovered.phase, Phase::Failed);
        assert!(recovered.job.is_none());
        assert_eq!(recovered.contexts.len(), 2);
    }

    #[tokio::test]
    async fn restore_and_register_routes_are_denied_until_the_tree_settles() {
        let (mut agent, _) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
        });
        agent
            .handle_command(Command::Restore(vec![node(1, Phase::Suspended)]))
            .await
            .expect("restore an idle tree");
        assert!(matches!(
            agent.handle_command(Command::Restore(Vec::new())).await,
            Err(CoreError::Denied(_))
        ));
        assert!(matches!(
            agent
                .handle_command(Command::RegisterRoutes(vec![route("late")]))
                .await,
            Err(CoreError::Denied(_))
        ));
        assert!(agent.tree.node(1).is_some());
        assert!(agent.router.routes().next().is_none());
    }

    #[tokio::test]
    async fn register_routes_replaces_every_route() {
        let (mut agent, _) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
        });
        agent
            .handle_command(Command::RegisterRoutes(vec![
                route("first"),
                route("second"),
            ]))
            .await
            .expect("register the routes");
        agent
            .handle_command(Command::RegisterRoutes(vec![route("third")]))
            .await
            .expect("replace the routes");
        let names: Vec<&str> = agent
            .router
            .routes()
            .map(|route| route.name.as_str())
            .collect();
        assert_eq!(names, vec!["third"]);
        assert!(agent.router.spec("first").is_none());
        assert!(agent.router.spec("third").is_some());
    }

    #[tokio::test]
    async fn register_mcp_follows_the_same_gate() {
        let (mut agent, _) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
        });
        agent
            .handle_command(Command::RegisterMcp(Arc::new(Mcp)))
            .await
            .expect("register the mcp caller");
        agent
            .handle_command(Command::Restore(vec![node(1, Phase::Suspended)]))
            .await
            .expect("restore an idle tree");
        assert!(matches!(
            agent
                .handle_command(Command::RegisterMcp(Arc::new(Mcp)))
                .await,
            Err(CoreError::Denied(_))
        ));
    }

    #[tokio::test]
    async fn the_handle_reports_a_denied_command() {
        let handle = Agent::start(AgentOptions {
            cancel: CancellationToken::new(),
        });
        handle
            .restore(vec![node(1, Phase::Suspended)])
            .await
            .expect("restore an idle tree");
        match handle.register_routes(vec![route("late")]).await {
            Err(CoreError::Denied(reason)) => assert_eq!(reason, "tree is not quiescent"),
            other => panic!("expected a denied command, got {other:?}"),
        }
        handle.shutdown();
    }

    struct Mcp;

    #[async_trait::async_trait]
    impl McpCaller for Mcp {
        async fn call(&self, _name: &str, _arguments: Value) -> Result<Value> {
            Ok(Value::Null)
        }

        async fn list_tools(&self) -> Vec<Spec> {
            Vec::new()
        }
    }

    fn route(name: &str) -> Route {
        Route {
            name: name.to_string(),
            model: Model::new(
                "model",
                AdapterType::OpenAICompletion,
                "http://localhost",
                "key",
            ),
            description: String::new(),
            mode: false,
            fork: false,
        }
    }

    fn node(id: NodeId, phase: Phase) -> Node {
        Node {
            id,
            parent: None,
            children: Vec::new(),
            route: None,
            phase,
            job: None,
            detached: false,
            task_id: None,
            task_pending: Vec::new(),
            contexts: Vec::new(),
            pending: Vec::new(),
            result: None,
            delivered: true,
            error: None,
        }
    }
}
