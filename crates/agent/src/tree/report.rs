use super::{Node, NodeId, Outcome, Phase, Spawn};
use crate::context::Context;
use crate::error::{CoreError, Result};
use ai::Content;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::iter;

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("Node", 6)?;
        state.serialize_field("node_id", &self.id())?;
        state.serialize_field("children", self.children())?;
        state.serialize_field("spawn", &self.spawn())?;
        state.serialize_field("phase", &self.phase())?;
        state.serialize_field("background", &self.spawn().is_some_and(Spawn::is_detached))?;
        state.serialize_field("created_at", &self.created_at())?;
        state.end()
    }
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
            && let Some(message) = self.turn_output().and_then(Context::message_data)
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
    nodes: Vec<Node>,
}

impl TaskSnapshot {
    pub fn new(mut nodes: Vec<Node>) -> Self {
        nodes.sort_unstable_by_key(Node::id);
        Self { nodes }
    }

    fn find(&self, id: NodeId) -> Option<&Node> {
        let index = self.nodes.binary_search_by_key(&id, Node::id).ok()?;
        self.nodes.get(index)
    }

    pub fn node(&self, node_id: NodeId) -> Result<&Node> {
        self.find(node_id)
            .ok_or_else(|| CoreError::Denied(format!("unknown node {node_id}")))
    }

    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = &Node> {
        iter::successors(self.find(id), |node| self.find(node.parent()?))
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.iter()
    }

    pub fn into_subtree(self, root: Option<NodeId>) -> Result<Vec<Node>> {
        let Some(id) = root else {
            return Ok(self.nodes);
        };
        self.node(id)?;
        // Node IDs follow creation order, so the parent precedes every descendant.
        let mut subtree = Vec::new();
        for node in self.nodes {
            if node.id() == id
                || node
                    .parent()
                    .is_some_and(|parent| subtree.binary_search_by_key(&parent, Node::id).is_ok())
            {
                subtree.push(node);
            }
        }
        Ok(subtree)
    }
}
