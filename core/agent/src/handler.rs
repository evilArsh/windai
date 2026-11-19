use crate::error::{CoreError, Result};
use crate::jobs::{Jobs, TaskContext};
use crate::router::{Route, Router};
use crate::tree::event::{Effect, Event, TreeEvent};
use crate::tree::{JobId, Node, NodeId, Tree};
use futures::future::err;
use std::mem;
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
        parent: Option<NodeId>,
        input: Vec<Content>,
        router_name: String,
        detached: bool,
    ) -> Result<()> {
        self.event_tx
            .send(Event::Spawn {
                router_name,
                parent,
                input,
                detached,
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

    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        // Router::routes
        todo!()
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
    pub entries: Vec<Route>,
}

pub struct Agent {
    tree: Tree,
    event_rx: mpsc::Receiver<Event>,
    cancel: CancellationToken,
    jobs: Jobs,
    router: Router,
    // dispatcher: Arc<Dispatcher>,
}
impl Agent {
    pub fn new(options: AgentOptions) -> (Self, AgentHandle) {
        let router = Router::new(options.entries);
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
                    node.router_name,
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
            Effect::Launch { node } => {
                self.launch(node);
            }
            Effect::Stop { node, job } => {
                // todo
                self.jobs.stop(node, job)
            }
        }
    }

    async fn launch(&mut self, node_id: NodeId) -> Option<Event> {
        let Some(node) = self.tree.node_mut(node_id) else {
            log::error!("Launch failed, node {node_id} not found");
            return None;
        };
        let Some(job_id) = node.job else {
            return Some(Event::Failed {
                node: node_id,
                job: None,
                error: format!("Launch failed, job_id of {node_id} not found"),
            });
        };
        let Some(router_name) = node.router_name.as_deref() else {
            return Some(Event::Failed {
                node: node_id,
                job: Some(job_id),
                error: format!("Launch failed, no router for {node_id} found"),
            });
        };

        let ctx = TaskContext {
            node: node.id,
            job: job_id,
            cancel: self.cancel.child_token(),
        };

        match self
            .router
            .build(router_name, &mut node.contexts, mem::take(&mut node.pending))
        {
            Ok(task) => {
                self.jobs.launch(ctx, task);
                return None;
            }
            Err(error) => {
                return Some(Event::Failed {
                    node: node_id,
                    job: Some(job_id),
                    error: error.to_string(),
                });
            }
        };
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
