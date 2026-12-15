use agent::block::{Block, BlockDelta};
use agent::context::{Context, Kind};
use agent::handler::AgentHandle;
use agent::tools::ToolDelta;
use agent::tree::{Node, NodeId, Phase};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::broadcast::{Receiver, error::TryRecvError};
use topic::Result;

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
        self.nodes.iter().any(|n| {
            matches!(
                n.phase(),
                Phase::Running | Phase::Awaiting | Phase::Suspended
            )
        })
    }
}

pub struct Session {
    pub handle: AgentHandle,
    pub view: View,
    events: Receiver<Context>,
}

impl Session {
    pub async fn open(handle: AgentHandle) -> Result<Self> {
        let events = handle.subscribe();
        let nodes = Arc::new(handle.snapshot().await?);
        Ok(Self {
            handle,
            events,
            view: View {
                nodes,
                ..View::default()
            },
        })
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
        }
        Ok(true)
    }
}
