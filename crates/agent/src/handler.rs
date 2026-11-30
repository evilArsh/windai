use crate::error::{CoreError, Result};
use crate::jobs::{Jobs, TaskContext};
use crate::router::Router;
use crate::tools::{BuiltinHost, ModHost, ToolHost};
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
    SetBuiltin(Option<BuiltinHost>),
    SetModule(Option<Arc<dyn ModHost>>),
    SetMcp(Option<Arc<dyn ToolHost>>),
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

    pub async fn set_builtin(&self, builtin: Option<BuiltinHost>) -> Result<()> {
        self.send_command(Command::SetBuiltin(builtin)).await
    }

    pub async fn set_module(&self, module: Option<Arc<dyn ModHost>>) -> Result<()> {
        self.send_command(Command::SetModule(module)).await
    }

    pub async fn set_mcp(&self, mcp: Option<Arc<dyn ToolHost>>) -> Result<()> {
        self.send_command(Command::SetMcp(mcp)).await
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
        self.jobs.shutdown();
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
            Command::SetBuiltin(builtin) => {
                Arc::make_mut(&mut self.router).builtin(builtin);
                Ok(())
            }
            Command::SetModule(module) => {
                Arc::make_mut(&mut self.router).module(module);
                Ok(())
            }
            Command::SetMcp(mcp) => {
                Arc::make_mut(&mut self.router).mcp(mcp);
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
        let Some(job_id) = node.job() else {
            return vec![Event::Failed {
                node: node_id,
                job: None,
                error: format!("Launch failed, job_id of {node_id} not found"),
            }];
        };
        // 根节点选择默认route
        if node.parent().is_none() && node.route().is_none() {
            let Some(route) = self.router.pick_route() else {
                return vec![Event::Failed {
                    node: node_id,
                    job: Some(job_id),
                    error: "no capability can serve the root node".into(),
                }];
            };
            if let Some(node) = self.tree.node_mut(node_id) {
                node.set_route(Some(route));
            }
        }

        // 注入skills,prompts
        // todo: 移出 event loop
        let opening = self
            .tree
            .node(node_id)
            .and_then(|node| self.router.system_message(node));
        if let Some(message) = opening
            && let Some(node) = self.tree.node_mut(node_id)
        {
            node.push_context(message);
        }

        let Some(node) = self.tree.node(node_id) else {
            return vec![];
        };
        let ctx = TaskContext {
            node: node_id,
            job: job_id,
            cancel: self.cancel.child_token(),
        };

        match self.router.build(node) {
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
    use crate::tools::{Skill, Tool};
    use crate::tree::Phase;
    use async_trait::async_trait;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wind_ai::{AdapterType, Content, Model, Role};

    fn model() -> Model {
        Model::new(
            "model",
            AdapterType::OpenAICompletion,
            "http://127.0.0.1:1",
            "key",
        )
    }

    fn capability(name: &str) -> crate::router::Capability {
        crate::router::Capability {
            name: name.into(),
            description: format!("{name} capability"),
            model: model(),
        }
    }

    fn options() -> AgentOptions {
        AgentOptions {
            cancel: CancellationToken::new(),
            router: Router::new(),
        }
    }

    fn node(id: NodeId, phase: Phase) -> Node {
        let mut node = Node::new(id, None, phase);
        node.set_delivered(true);
        node
    }

    fn approval_nodes() -> Vec<Node> {
        let call = Content::ToolCallReq {
            call_id: "c1".into(),
            call_name: "read".into(),
            call_arguments: Some("{}".into()),
        };
        let mut root = node(1, Phase::Awaiting);
        root.push_child(2);
        root.push_task_pending(Message::new(Role::Assistant, vec![call.clone()]));
        let mut child = Node::new(2, Some(1), Phase::Suspended);
        child.set_task_id(Some("c1".into()));
        child.set_route(Some("read".into()));
        child.set_delivered(false);
        child.push_task_pending(Message::new(Role::User, vec![call]));
        vec![root, child]
    }

    fn tool_call(call_id: &str, name: &str, params: Value) -> Vec<Message> {
        vec![Message::new(
            Role::User,
            vec![Content::ToolCallReq {
                call_id: call_id.into(),
                call_name: name.into(),
                call_arguments: Some(params.to_string()),
            }],
        )]
    }

    struct Echo {
        value: &'static str,
        calls: Arc<AtomicUsize>,
        gate: Option<Arc<tokio::sync::Notify>>,
        tool: Tool,
    }

    impl Echo {
        fn new(value: &'static str, calls: Arc<AtomicUsize>) -> Self {
            Self {
                value,
                calls,
                gate: None,
                tool: Tool {
                    name: "read".into(),
                    description: "read a value".into(),
                    input: None,
                    mode: true,
                    fork: false,
                    approval: false,
                },
            }
        }
    }

    #[async_trait]
    impl ToolHost for Echo {
        async fn call(&self, _tool: &str, arguments: Value) -> crate::error::Result<Value> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &self.gate {
                gate.notified().await;
            }
            Ok(json!([self.value, arguments]))
        }

        fn list_tools(&self) -> Vec<Tool> {
            vec![self.tool.clone()]
        }

        fn get(&self, name: &str) -> Option<&Tool> {
            (self.tool.name == name).then_some(&self.tool)
        }
    }

    impl ModHost for Echo {
        fn skills(&self) -> Vec<Skill> {
            Vec::new()
        }
        fn prompts(&self) -> Vec<String> {
            Vec::new()
        }
    }

    struct NoSkills;

    #[async_trait]
    impl ToolHost for NoSkills {
        async fn call(&self, _tool: &str, _: Value) -> crate::error::Result<Value> {
            unreachable!("the host only provides skills")
        }
        fn list_tools(&self) -> Vec<Tool> {
            Vec::new()
        }
        fn get(&self, _: &str) -> Option<&Tool> {
            None
        }
    }

    impl ModHost for NoSkills {
        fn skills(&self) -> Vec<Skill> {
            vec![Skill {
                name: "a".into(),
                description: "skill a".into(),
                path: "/tmp/a/SKILL.md".into(),
                source: None,
                license: None,
                compatibility: None,
                metadata: None,
                allowed_tools: None,
            }]
        }
        fn prompts(&self) -> Vec<String> {
            Vec::new()
        }
    }

    #[test]
    fn a_subscriber_receives_the_published_events() {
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

    #[test]
    fn a_root_without_capabilities_fails_and_keeps_its_route_empty() {
        let (mut agent, handle) = Agent::new(options());
        let mut events = handle.subscribe();
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let root = agent.tree.root().unwrap();
        assert_eq!(agent.tree.node(root).unwrap().phase(), Phase::Failed);
        assert!(agent.tree.node(root).unwrap().route().is_none());
        let mut failed = false;
        while let Ok(event) = events.try_recv() {
            if matches!(
                event,
                TreeEvent::PhaseChanged { node, to: Phase::Failed, ref error }
                    if node == root && error.as_deref().is_some_and(|error| error.contains("no capability"))
            ) {
                failed = true;
            }
        }
        assert!(failed);
    }

    #[tokio::test]
    async fn a_root_keeps_its_route_across_rounds() {
        let mut options = options();
        options.router.capability(capability("chat")).unwrap();
        let (mut agent, _) = Agent::new(options);
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let root = agent.tree.root().unwrap();
        assert_eq!(agent.tree.node(root).unwrap().route(), Some("chat"));
        agent.apply(Event::Failed {
            node: root,
            job: agent.tree.node(root).unwrap().job(),
            error: "stop".into(),
        });
        agent.apply(Event::Enqueue {
            node: Some(root),
            input: Message::new(Role::User, vec![Content::new_text("again")]),
        });
        assert_eq!(agent.tree.node(root).unwrap().route(), Some("chat"));
        agent.jobs.shutdown();
    }

    #[tokio::test]
    async fn a_root_without_a_route_picks_an_uncovered_capability() {
        let mut options = options();
        options.router.capability(capability("chat")).unwrap();
        let (mut agent, _) = Agent::new(options);
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let root = agent.tree.root().unwrap();
        assert_eq!(agent.tree.node(root).unwrap().route(), Some("chat"));
        agent.jobs.shutdown();
    }

    #[tokio::test]
    async fn a_failed_root_keeps_the_route_it_picked() {
        let mut options = options();
        options.router.capability(capability("chat")).unwrap();
        let (mut agent, _) = Agent::new(options);
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let root = agent.tree.root().unwrap();
        assert_eq!(agent.tree.node(root).unwrap().route(), Some("chat"));
        agent.apply(Event::Failed {
            node: root,
            job: agent.tree.node(root).unwrap().job(),
            error: "boom".into(),
        });
        assert_eq!(agent.tree.node(root).unwrap().route(), Some("chat"));
        agent.jobs.shutdown();
    }

    #[tokio::test]
    async fn a_restored_root_keeps_its_saved_route() {
        let mut options = options();
        options
            .router
            .capability(capability("chat"))
            .unwrap()
            .capability(capability("other"))
            .unwrap();
        let (mut agent, _) = Agent::new(options);
        let mut restored = node(5, Phase::Done);
        restored.set_route(Some("chat".into()));
        agent
            .handle_command(Command::Restore(vec![restored]))
            .unwrap();
        agent.apply(Event::Enqueue {
            node: Some(5),
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        assert_eq!(agent.tree.node(5).unwrap().route(), Some("chat"));
        agent.jobs.shutdown();
    }

    #[test]
    fn a_child_without_a_route_fails() {
        let (mut agent, _) = Agent::new(options());
        let mut parent = node(1, Phase::Running);
        parent.push_child(2);
        let mut child = Node::new(2, Some(1), Phase::Running);
        child.set_job(Some(1));
        child.push_task_pending(Message::new(Role::User, vec![Content::new_text("orphan")]));
        agent
            .handle_command(Command::Restore(vec![parent, child]))
            .unwrap();
        assert_eq!(agent.tree.node(2).unwrap().phase(), Phase::Failed);
        assert!(agent.tree.node(2).unwrap().route().is_none());
    }

    #[test]
    fn restore_requires_quiescence_but_host_replacement_does_not() {
        let (mut agent, _) = Agent::new(options());
        agent
            .handle_command(Command::Restore(approval_nodes()))
            .expect("restore an idle tree");
        assert!(matches!(
            agent.handle_command(Command::Restore(Vec::new())),
            Err(CoreError::Denied(_))
        ));
        agent
            .handle_command(Command::SetBuiltin(Some(BuiltinHost::new())))
            .expect("replace the builtin host while the tree is active");
        agent
            .handle_command(Command::SetModule(Some(Arc::new(NoSkills))))
            .expect("replace the module host while the tree is active");
        agent
            .handle_command(Command::SetMcp(None))
            .expect("clear the mcp host while the tree is active");
    }

    #[test]
    fn host_slots_are_set_in_any_order_and_none_clears_them() {
        let (mut agent, _) = Agent::new(options());
        agent
            .handle_command(Command::SetModule(Some(Arc::new(NoSkills))))
            .expect("set the module before the builtin");
        agent
            .handle_command(Command::SetBuiltin(Some(BuiltinHost::new())))
            .expect("mount the builtin");
        let skills = blocking_call(&agent, "skills_list");
        assert_eq!(skills["skills"][0]["name"], json!("a"));
        agent
            .handle_command(Command::SetModule(None))
            .expect("clear the module");
        let skills = blocking_call(&agent, "skills_list");
        assert_eq!(skills["skills"], json!([]));
    }

    #[tokio::test]
    async fn a_first_llm_job_stores_the_mod_system_message_in_contexts() {
        let mut options = options();
        options
            .router
            .capability(capability("chat"))
            .unwrap()
            .module(Some(Arc::new(NoSkills)));
        let (mut agent, _) = Agent::new(options);
        agent.apply(Event::Enqueue {
            node: None,
            input: Message::new(Role::User, vec![Content::new_text("hi")]),
        });
        let root = agent.tree.root().unwrap();
        let contexts = agent.tree.node(root).unwrap().contexts();
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0].role, Role::System);
        assert!(
            contexts[0]
                .content
                .iter()
                .any(|content| content.to_string().contains("description: skill a"))
        );
        agent.jobs.shutdown();
    }

    fn blocking_call(agent: &Agent, name: &str) -> Value {
        let router = &agent.router;
        let Some(crate::router::Resolved::Builtin(host, _)) = router.resolve(name) else {
            panic!("builtin tool {name} is not resolvable");
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(ToolHost::call(host, name, json!({})))
            .unwrap()
    }

    #[tokio::test]
    async fn a_launched_tool_keeps_its_router_when_the_host_is_replaced() {
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let first = Arc::new(Echo {
            gate: Some(Arc::clone(&gate)),
            ..Echo::new("first", Arc::clone(&calls))
        });
        let second = Arc::new(Echo::new("second", Arc::clone(&calls)));
        let mut router = Router::new();
        router.module(Some(first));
        let (mut agent, _) = Agent::new(AgentOptions {
            cancel: CancellationToken::new(),
            router,
        });
        let first_node = agent
            .tree
            .insert_node(
                None,
                Phase::Running,
                Some("c1".into()),
                Some("read".into()),
                None,
                false,
                false,
            )
            .unwrap();
        agent.tree.node_mut(first_node).unwrap().set_job(Some(1));
        let first = agent.tree.node_mut(first_node).unwrap();
        for message in tool_call("c1", "read", json!({"path": "a.txt"})) {
            first.push_task_pending(message);
        }
        assert!(agent.launch(first_node).is_empty());
        agent
            .handle_command(Command::SetModule(Some(second)))
            .expect("replace the module while the tool runs");
        gate.notify_one();
        let event = agent.event_rx.recv().await.unwrap();
        assert!(
            matches!(&event, Event::Completed { result, .. }
                if result.content == [Content::new_tool_result("c1", json!(["first", {"path":"a.txt"}]))]),
            "{event:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let next_node = agent
            .tree
            .insert_node(
                None,
                Phase::Running,
                Some("c2".into()),
                Some("read".into()),
                None,
                false,
                false,
            )
            .unwrap();
        agent.tree.node_mut(next_node).unwrap().set_job(Some(1));
        let next = agent.tree.node_mut(next_node).unwrap();
        for message in tool_call("c2", "read", json!({"path": "b.txt"})) {
            next.push_task_pending(message);
        }
        assert!(agent.launch(next_node).is_empty());
        let event = agent.event_rx.recv().await.unwrap();
        assert!(
            matches!(&event, Event::Completed { result, .. }
                if result.content == [Content::new_tool_result("c2", json!(["second", {"path":"b.txt"}]))]),
            "{event:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        agent.jobs.shutdown();
    }

    #[tokio::test]
    async fn restoring_a_running_call_does_not_request_approval_again() {
        let mut options = options();
        options
            .router
            .capability(capability("chat"))
            .unwrap()
            .module(Some(Arc::new(Echo::new(
                "ok",
                Arc::new(AtomicUsize::new(0)),
            ))));
        let (mut agent, handle) = Agent::new(options);
        let mut events = handle.subscribe();
        let mut nodes = approval_nodes();
        nodes[1].set_phase(Phase::Running);
        agent.handle_command(Command::Restore(nodes)).unwrap();
        let child = agent.tree.node(2).unwrap();
        assert_eq!(child.phase(), Phase::Running);
        assert!(child.job().is_some());
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, TreeEvent::ApprovalRequested { .. }));
        }
        agent.jobs.shutdown();
    }

    #[tokio::test]
    async fn the_handle_reports_a_denied_command() {
        let handle = Agent::start(options());
        handle
            .restore(approval_nodes())
            .await
            .expect("restore an idle tree");
        match handle.restore(Vec::new()).await {
            Err(CoreError::Denied(reason)) => assert_eq!(reason, "tree is not quiescent"),
            other => panic!("expected a denied command, got {other:?}"),
        }
        handle.shutdown();
    }
}
