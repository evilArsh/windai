use crate::error::{CoreError, Result};
use crate::jobs::{Jobs, TaskContext};
use crate::tree::event::{Effect, Event, TreeEvent};
use crate::tree::{JobId, Node, NodeId, TaskKind, Tree};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wind_ai::Content;

/// 事件循环最多积压的事件数
const EVENT_CAPACITY: usize = 1024;

#[derive(Clone)]
pub struct AgentHandle {
    event_tx: mpsc::Sender<Event>,
    cancel: CancellationToken,
}

impl AgentHandle {
    pub async fn spawn(
        &self,
        kind: TaskKind,
        parent: Option<NodeId>,
        input: Vec<Content>,
        detached: bool,
    ) -> Result<()> {
        self.event_tx
            .send(Event::Spawn {
                parent,
                detached,
                input,
            })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub async fn enqueue(&self, node: NodeId, input: Vec<Content>) -> Result<()> {
        self.event_tx
            .send(Event::Enqueue { node, input })
            .await
            .map_err(|_| CoreError::Closed)
    }

    pub async fn cancel(&self, node: NodeId) -> Result<()> {
        self.event_tx
            .send(Event::CancelRequest { node })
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
}

pub struct Agent {
    tree: Tree,
    event_rx: mpsc::Receiver<Event>,
    cancel: CancellationToken,
    jobs: Jobs,
    // dispatcher: Arc<Dispatcher>,
}
impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let handle = AgentHandle {
            event_tx: event_tx.clone(),
            cancel: options.cancel.clone(),
        };
        let mut tree = Tree::new();
        let jobs = Jobs::new(event_tx);

        if let Some(nodes) = options.restored {
            for node in nodes {
                tree.restore_node(
                    node.id,
                    node.parent,
                    node.children,
                    node.phase,
                    node.detached,
                    Some(node.contexts),
                    Some(node.pending),
                    node.result,
                );
            }
        }

        let agent = Self {
            tree,
            event_rx,
            cancel: options.cancel,
            jobs,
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
                        // if let Some(applied) = command.applied {
                        //     let _ = applied.send(());
                        // }
                    },
                    None => break,
                },
            }
        }
        self.jobs.shutdown();
    }

    async fn apply(&mut self, event: Event) {
        for effect in self.tree.reduce(event) {
            self.execute(effect).await;
        }
    }

    async fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::Publish(event) => self.notify(event),
            Effect::Launch { node, job } => {
                self.launch(node, job);
            }
            Effect::Stop { node, job } => {
                // todo
                // self.jobs.stop(node, job)
            }
        }
    }

    /// todo:
    /// 子任务包含: llm,audio,video,ocr,tool_call,
    /// 其中任务类型又包括sync或background
    /// 1. event bus hook
    /// 2. ruleset hook
    /// 3. mod (prompts,tools,skills,mcp,) hook
    async fn launch(&mut self, node: NodeId, job: JobId) {
        let mut ctx = TaskContext {
            node,
            job,
            cancel: CancellationToken::new(),
            input: todo!(),
        };
        // match self.router.build(&self.tree, node) {
        //     Ok(task) => self.jobs.launch(ctx, task),
        //     Err(error) => {
        //         let _ = ctx
        //             .event_tx
        //             .send(Event::Failed {
        //                 node,
        //                 job,
        //                 error: error.to_string(),
        //             })
        //             .await;
        //     }
        // }

        // let ctx = TaskContext {
        //     node: todo!(),
        //     job: todo!(),
        //     cancel: todo!(),
        //     contexts: todo!(),
        //     input: todo!(),
        //     adapter: todo!(),
        //     model: todo!(),
        //     tools: todo!(),
        //     base_url: todo!(),
        //     api_key: todo!(),
        // };
    }

    /// todo: 接入eventbus后再做
    fn notify(&self, event: TreeEvent) {
        // match event {
        //     TreeEvent::NodeCreated { node, parent } => self.dispatcher.notify(
        //         &CORE_AGENT_SPAWN,
        //         &observe_cx(self.topic_id, *node),
        //         AgentSpawn {
        //             instance_id: *node,
        //             parent_id: *parent,
        //             detached: self.tree.is_detached(*node),
        //         },
        //     ),
        //     TreeEvent::PhaseChanged { node, to, detail } => {
        //         self.dispatcher.notify(
        //             &CORE_AGENT_STATUS,
        //             &observe_cx(self.topic_id, *node),
        //             AgentStatus {
        //                 instance_id: *node,
        //                 phase: to.as_str().to_owned(),
        //                 detail: detail.clone(),
        //             },
        //         );
        //     }
        //     TreeEvent::Sealed { root } => self.dispatcher.notify(
        //         &CORE_AGENT_SEALED,
        //         &observe_cx(self.topic_id, *root),
        //         AgentSealed { instance_id: *root },
        //     ),
        // }
    }
}

// pub enum AnyTask {
//     Llm(llm::LlmTask),
//     Ocr(dsocr::DsOcrTask),
//     Tool(toolcall::ToolTask),
//     Mcp(mcpcall::McpCallTask),
// }

// impl AnyTask {
//     async fn run(self, ctx: TaskContext) {
//         match self {
//             Self::Llm(task) => task.run(ctx).await,
//             Self::Ocr(task) => task.run(ctx).await,
//             Self::Tool(task) => task.run(ctx).await,
//             Self::Mcp(task) => task.run(ctx).await,
//         }
//     }
// }
