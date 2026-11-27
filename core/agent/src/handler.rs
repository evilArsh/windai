use crate::error::{CoreError, Result};
use crate::jobs::{Jobs, TaskContext};
use crate::router::{Route, RouteSource, Router};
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
    RegisterRoutes(RouteSource, Vec<Route>),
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

    pub async fn register_routes(&self, source: RouteSource, routes: Vec<Route>) -> Result<()> {
        self.send_command(Command::RegisterRoutes(source, routes))
            .await
    }

    pub async fn approve(&self, node: NodeId, task_id: impl Into<String>) -> Result<()> {
        self.event_tx
            .send(Event::Approve {
                node,
                task_id: task_id.into(),
            })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub async fn deny(
        &self,
        node: NodeId,
        task_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<()> {
        self.event_tx
            .send(Event::Deny {
                node,
                task_id: task_id.into(),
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
    jobs: Jobs,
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
            jobs: Jobs::new(event_tx),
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
            Command::RegisterRoutes(source, routes) => {
                Arc::make_mut(&mut self.router).replace(source, routes)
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
        if node
            .route
            .as_deref()
            .and_then(|name| self.router.get(name))
            .is_some_and(|route| !route.is_capability())
            && !node.is_tool_child()
        {
            return vec![Event::Failed {
                node: node_id,
                job: Some(job_id),
                error: "stored tool input does not match node".into(),
            }];
        }
        let ctx = TaskContext {
            node: node_id,
            job: job_id,
            cancel: self.cancel.child_token(),
        };

        match self
            .router
            .build(node.route.as_deref(), &node.contexts, &node.task_pending)
        {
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
    use crate::tree::Phase;
    use wind_ai::{AdapterType, Content, Model, Role};

    fn options() -> AgentOptions {
        AgentOptions {
            cancel: CancellationToken::new(),
            router: Router::new("chat"),
        }
    }

    #[tokio::test]
    async fn invalid_replacement_keeps_the_configured_default() {
        let mut router = Router::new("chat");
        router
            .replace(RouteSource::Host, vec![route("chat")])
            .unwrap();
        let (mut agent, _) = Agent::new(AgentOptions {
            router,
            cancel: CancellationToken::new(),
        });
        assert!(
            agent
                .handle_command(Command::RegisterRoutes(
                    RouteSource::Host,
                    vec![route("other")]
                ))
                .await
                .is_err()
        );
        assert!(agent.router.get("chat").is_some());
        assert!(agent.router.get("other").is_none());
    }

    #[tokio::test]
    async fn a_subscriber_receives_the_published_events() {
        let (mut agent, handle) = Agent::new(options());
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
        let (mut agent, handle) = Agent::new(options());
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
            if *node == root && content.clone().to_text().contains("chat"))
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
        let (mut agent, _) = Agent::new(options());
        let input = Message::new(Role::User, vec![Content::new_file_source("input.pdf")]);
        agent.tree.reduce(Event::Enqueue {
            node: None,
            input: input.clone(),
        });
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
        let (mut agent, _) = Agent::new(options());
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let created = agent.tree.root().unwrap();
        assert_eq!(agent.tree.node(created).unwrap().phase, Phase::Failed);

        let mut running = node(7, Phase::Running);
        running.task_pending = vec![Message::new(Role::User, vec![Content::new_text("work")])];
        agent
            .handle_command(Command::Restore(vec![node(3, Phase::Done), running]))
            .await
            .expect("restore the nodes");

        assert!(agent.tree.node(created).is_none());
        assert_eq!(agent.tree.nodes().count(), 2);
        assert_eq!(agent.tree.root(), Some(3));
        assert_eq!(agent.tree.node(3).unwrap().phase, Phase::Done);
        let recovered = agent.tree.node(7).unwrap();
        assert_eq!(recovered.phase, Phase::Failed);
        assert!(recovered.job.is_none());
        assert_eq!(recovered.contexts.len(), 2);
    }

    #[tokio::test]
    async fn restore_and_register_routes_are_denied_until_the_tree_settles() {
        let (mut agent, _) = Agent::new(options());
        agent
            .handle_command(Command::Restore(approval_nodes()))
            .await
            .expect("restore an idle tree");
        assert!(matches!(
            agent.handle_command(Command::Restore(Vec::new())).await,
            Err(CoreError::Denied(_))
        ));
        assert!(matches!(
            agent
                .handle_command(Command::RegisterRoutes(
                    RouteSource::Host,
                    vec![route("late")]
                ))
                .await,
            Err(CoreError::Denied(_))
        ));
        assert!(agent.tree.node(1).is_some());
        assert!(agent.router.get("late").is_none());
    }

    #[tokio::test]
    async fn register_routes_replaces_every_route() {
        let (mut agent, _) = Agent::new(options());
        agent
            .handle_command(Command::RegisterRoutes(
                RouteSource::Host,
                vec![route("chat"), route("second")],
            ))
            .await
            .expect("register the routes");
        agent
            .handle_command(Command::RegisterRoutes(
                RouteSource::Host,
                vec![route("chat"), route("third")],
            ))
            .await
            .expect("replace the routes");
        assert!(agent.router.get("chat").is_some());
        assert!(agent.router.get("second").is_none());
        assert!(agent.router.get("third").is_some());
    }

    #[tokio::test]
    async fn unloading_a_mod_requires_a_quiescent_tree() {
        let (mut agent, _) = Agent::new(options());
        agent
            .handle_command(Command::Restore(approval_nodes()))
            .await
            .expect("restore an idle tree");
        assert!(matches!(
            agent
                .handle_command(Command::RegisterRoutes(
                    RouteSource::Mod("demo".into()),
                    vec![]
                ))
                .await,
            Err(CoreError::Denied(_))
        ));
    }

    #[tokio::test]
    async fn restoring_a_running_call_does_not_request_approval_again() {
        use crate::tool::Spec;
        let mut options = options();
        options
            .router
            .replace(RouteSource::Host, vec![route("chat")])
            .unwrap();
        let mut protected = Route::module(
            Spec {
                name: "read".into(),
                description: String::new(),
                parameters: None,
            },
            "files",
            "read",
            None,
        );
        protected.approval = true;
        options
            .router
            .replace(RouteSource::Mod("files".into()), vec![protected])
            .unwrap();
        let (mut agent, handle) = Agent::new(options);
        let mut events = handle.subscribe();
        let mut nodes = approval_nodes();
        nodes[1].phase = Phase::Running;
        agent.handle_command(Command::Restore(nodes)).await.unwrap();
        let child = agent.tree.node(2).unwrap();
        assert_eq!(child.phase, Phase::Running);
        assert!(child.job.is_some());
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, TreeEvent::ApprovalRequested { .. }));
        }
    }

    #[tokio::test]
    async fn the_handle_reports_a_denied_command() {
        let handle = Agent::start(options());
        handle
            .restore(approval_nodes())
            .await
            .expect("restore an idle tree");
        match handle
            .register_routes(RouteSource::Host, vec![route("late")])
            .await
        {
            Err(CoreError::Denied(reason)) => assert_eq!(reason, "tree is not quiescent"),
            other => panic!("expected a denied command, got {other:?}"),
        }
        handle.shutdown();
    }

    fn route(name: &str) -> Route {
        Route::capability(
            name,
            Model::new(
                "model",
                AdapterType::OpenAICompletion,
                "http://localhost",
                "key",
            ),
        )
    }

    fn approval_nodes() -> Vec<Node> {
        let call = Content::ToolCallReq {
            call_id: "c1".into(),
            call_name: "read".into(),
            call_arguments: Some("{}".into()),
        };
        let mut root = node(1, Phase::Awaiting);
        root.children.push(2);
        root.task_pending
            .push(Message::new(Role::Assistant, vec![call.clone()]));
        let mut child = node(2, Phase::Suspended);
        child.parent = Some(1);
        child.task_id = Some("c1".into());
        child.route = Some("read".into());
        child.delivered = false;
        child
            .task_pending
            .push(Message::new(Role::User, vec![call]));
        vec![root, child]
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
