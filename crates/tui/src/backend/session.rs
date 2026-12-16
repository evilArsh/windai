use agent::block::{Block, BlockDelta};
use agent::context::{Context, Kind, ModelId};
use agent::handler::AgentHandle;
use agent::tree::{Node, NodeId, Spawn, is_busy};
use ai::Content;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::broadcast::{Receiver, error::TryRecvError};
use tools::ToolDelta;
use topic::Result;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ApprovalId {
    pub topic: String,
    pub session: String,
    pub node: NodeId,
    pub call_id: String,
}

pub struct Approval {
    pub id: ApprovalId,
    pub path: Vec<NodeId>,
    pub model: Option<ModelId>,
    pub spawn: Spawn,
    pub at: i64,
}

#[derive(Clone, Default)]
pub struct Stream {
    pub blocks: BTreeMap<i64, Arc<Block>>,
    pub output: String,
    pub progress: Option<String>,
}

impl Stream {
    fn model(&mut self, delta: Vec<BlockDelta>) {
        for item in delta {
            match self.blocks.get_mut(&item.index) {
                Some(block) => {
                    Arc::make_mut(block).absorb(item.content);
                }
                None => {
                    self.blocks
                        .insert(item.index, Arc::new(Block::new(item.index, item.content)));
                }
            }
        }
    }

    fn tool(&mut self, delta: Vec<ToolDelta>) {
        for item in delta {
            match item {
                ToolDelta::Stdout { text }
                | ToolDelta::Stderr { text }
                | ToolDelta::Text { text } => self.output.push_str(&text),
                ToolDelta::Progress(p) => {
                    let total = p.total.map(|n| format!(" / {n}")).unwrap_or_default();
                    self.progress = Some(format!(
                        "{}{}  {}",
                        p.progress,
                        total,
                        p.message.unwrap_or_default()
                    ));
                }
            }
        }
        const LIMIT: usize = 64 * 1024;
        if self.output.len() > LIMIT {
            let start = self.output.ceil_char_boundary(self.output.len() - LIMIT);
            self.output.drain(..start);
        }
    }
}

#[derive(Clone, Default)]
pub struct View {
    pub nodes: Arc<Vec<Node>>,
    pub live: BTreeMap<NodeId, Stream>,
}

impl View {
    pub fn approval(&self, topic: &str, session: &str, node: &Node) -> Option<Approval> {
        if !node.phase().is_suspended() {
            return None;
        }
        let spawn = node.spawn()?;
        let call_id = spawn.call_id()?;
        let caller = node.parent().and_then(|id| self.node(id));
        let request = caller.and_then(|parent| {
            parent.contexts().entries().iter().rev().find(|entry| {
                entry.node == parent.id()
                    && entry.message_data().is_some_and(|message| {
                        message.role.is_assistant() && message.content.iter().any(|part| {
                        matches!(part, Content::ToolCallReq { call_id: id, .. } if id == call_id)
                    })
                    })
            })
        });
        let mut path: Vec<_> = std::iter::successors(caller, |n| self.node(n.parent()?))
            .map(Node::id)
            .collect();
        path.reverse();
        Some(Approval {
            id: ApprovalId {
                topic: topic.into(),
                session: session.into(),
                node: node.id(),
                call_id: call_id.into(),
            },
            path,
            model: request
                .and_then(Context::model_run)
                .map(|run| &run.id)
                .or_else(|| caller.and_then(Node::model))
                .cloned(),
            spawn: spawn.clone(),
            at: request.map_or(0, |entry| entry.at),
        })
    }

    pub fn root(&self) -> Option<&Node> {
        self.nodes.iter().find(|n| n.parent().is_none())
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes
            .binary_search_by_key(&id, Node::id)
            .ok()
            .map(|i| &self.nodes[i])
    }

    pub fn busy(&self) -> bool {
        is_busy(&self.nodes)
    }
}

pub struct Session {
    pub handle: AgentHandle,
    pub view: View,
    pub approvals: BTreeMap<NodeId, Arc<Approval>>,
    topic: String,
    id: String,
    events: Receiver<Context>,
}

impl Session {
    pub async fn open(topic: &str, id: &str, handle: AgentHandle) -> Result<Self> {
        let events = handle.subscribe();
        let mut session = Self {
            handle,
            events,
            approvals: BTreeMap::new(),
            topic: topic.into(),
            id: id.into(),
            view: View::default(),
        };
        session.refresh(true).await?;
        Ok(session)
    }

    pub async fn refresh(&mut self, mut snapshot: bool) -> Result<bool> {
        if !snapshot && self.events.is_empty() {
            return Ok(false);
        }
        loop {
            let entry = match self.events.try_recv() {
                Ok(entry) => entry,
                Err(TryRecvError::Lagged(_)) => {
                    self.view.live.clear();
                    snapshot = true;
                    continue;
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            };
            match entry.data {
                Kind::Delta { delta } => self.view.live.entry(entry.node).or_default().model(delta),
                Kind::ToolDelta { delta, .. } => {
                    self.view.live.entry(entry.node).or_default().tool(delta)
                }
                Kind::Phase { .. } | Kind::Message { .. } => {
                    self.view.live.remove(&entry.node);
                    snapshot = true;
                }
                _ => snapshot = true,
            }
        }
        if snapshot {
            let nodes = self.handle.snapshot().await?;
            self.view.live.retain(|id, _| {
                nodes
                    .iter()
                    .any(|n| n.id() == *id && n.phase().is_running())
            });
            self.view.nodes = Arc::new(nodes);
            self.approvals.retain(|id, _| {
                self.view
                    .node(*id)
                    .is_some_and(|n| n.phase().is_suspended())
            });
            for node in self.view.nodes.iter().filter(|n| n.phase().is_suspended()) {
                if !self.approvals.contains_key(&node.id())
                    && let Some(approval) = self.view.approval(&self.topic, &self.id, node)
                {
                    self.approvals.insert(node.id(), Arc::new(approval));
                }
            }
        }
        Ok(true)
    }
}
