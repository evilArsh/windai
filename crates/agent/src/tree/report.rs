use super::{Node, NodeId, Outcome, Phase, Spawn};
use crate::context::{Context, ModelId};
use crate::error::{CoreError, Result};
use ai::Content;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum WaitingFor {
    Approval,
    Children { node_ids: Vec<NodeId> },
}

#[derive(Debug, Serialize)]
pub struct NodeStatus {
    pub node_id: NodeId,
    pub parent_id: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub model: Option<ModelId>,
    pub tool: Option<String>,
    pub call_id: Option<String>,
    pub phase: Phase,
    pub outcome: Option<Outcome>,
    pub waiting_for: Option<WaitingFor>,
    pub background: bool,
    pub pending_count: usize,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub elapsed_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct TaskResult {
    pub node_id: NodeId,
    pub phase: Phase,
    pub outcome: Option<Outcome>,
    pub output: Option<Value>,
    pub error: Option<String>,
}

impl Node {
    pub fn task_result(&self) -> TaskResult {
        let outcome = self.outcome();
        let mut result = TaskResult {
            node_id: self.id(),
            phase: self.phase(),
            outcome,
            output: None,
            error: None,
        };
        if self.phase().is_terminal()
            && let Some(message) = self.task_output().and_then(Context::message_data)
        {
            if outcome == Some(Outcome::Succeeded) {
                result.output = Some(match message.content.as_slice() {
                    [Content::ToolCallRes { content, .. }] => content.clone(),
                    _ => Value::String(
                        message
                            .content
                            .iter()
                            .filter(|part| !matches!(part, Content::Reasoning { .. }))
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("\n\n"),
                    ),
                });
            } else {
                result.error = Some(message.clone().to_text());
            }
        }
        result
    }
}

pub struct TaskSnapshot {
    nodes: BTreeMap<NodeId, Node>,
    at_ms: i64,
}

impl TaskSnapshot {
    pub fn new(nodes: Vec<Node>) -> Self {
        Self {
            nodes: nodes.into_iter().map(|node| (node.id(), node)).collect(),
            at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    pub fn node(&self, node_id: NodeId) -> Result<&Node> {
        self.nodes
            .get(&node_id)
            .ok_or_else(|| CoreError::Denied(format!("unknown node {node_id}")))
    }

    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = &Node> {
        std::iter::successors(self.nodes.get(&id), |node| {
            node.parent().and_then(|parent| self.nodes.get(&parent))
        })
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    pub fn subtree(&self, root: Option<NodeId>) -> Result<Vec<&Node>> {
        let Some(id) = root else {
            return Ok(self.nodes().collect());
        };
        let mut ids = BTreeSet::new();
        let mut stack = vec![self.node(id)?];
        while let Some(node) = stack.pop() {
            if ids.insert(node.id()) {
                stack.extend(
                    node.children()
                        .iter()
                        .filter_map(|child| self.nodes.get(child)),
                );
            }
        }
        Ok(ids
            .into_iter()
            .filter_map(|id| self.nodes.get(&id))
            .collect())
    }

    pub fn status(&self, node: &Node) -> NodeStatus {
        let waiting_for = match node.phase() {
            Phase::Suspended => Some(WaitingFor::Approval),
            Phase::Awaiting => Some(WaitingFor::Children {
                node_ids: node
                    .children()
                    .iter()
                    .filter_map(|id| self.nodes.get(id))
                    .filter(|child| {
                        child.phase().is_busy() && !child.spawn().is_some_and(Spawn::is_detached)
                    })
                    .map(Node::id)
                    .collect(),
            }),
            _ => None,
        };
        let started_at_ms = node
            .task_messages()
            .rev()
            .find(|entry| entry.parent_id.is_none())
            .map_or(node.created_at(), |entry| entry.at);
        let finished_at_ms = node
            .phase()
            .is_terminal()
            .then(|| node.task_output().map_or(started_at_ms, |entry| entry.at));
        NodeStatus {
            node_id: node.id(),
            parent_id: node.parent(),
            children: node.children().to_vec(),
            model: node
                .contexts()
                .latest_reply(node.id())
                .and_then(Context::model)
                .cloned(),
            tool: node.spawn().map(|spawn| spawn.tool().to_owned()),
            call_id: node.spawn().and_then(Spawn::call_id).map(str::to_owned),
            phase: node.phase(),
            outcome: node.outcome(),
            waiting_for,
            background: node.spawn().is_some_and(Spawn::is_detached),
            pending_count: node.pending().len(),
            started_at_ms,
            finished_at_ms,
            elapsed_ms: finished_at_ms
                .unwrap_or(self.at_ms)
                .saturating_sub(started_at_ms)
                .max(0),
        }
    }
}
