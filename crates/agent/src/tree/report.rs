use super::{Node, NodeId, Outcome, Phase, Spawn};
use crate::context::Context;
use crate::error::{CoreError, Result};
use ai::Content;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
enum WaitingFor<'a> {
    Approval,
    Children { node_ids: &'a [NodeId] },
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let waiting = match self.phase() {
            Phase::Suspended => Some(WaitingFor::Approval),
            Phase::Awaiting => Some(WaitingFor::Children {
                node_ids: self.waiting_children(),
            }),
            _ => None,
        };
        let started = self
            .current_turn()
            .first()
            .filter(|entry| {
                entry
                    .message_data()
                    .is_some_and(|message| message.role.is_user())
            })
            .map_or(self.created_at(), |entry| entry.at);
        let finished = self
            .phase()
            .is_terminal()
            .then(|| self.turn_output().map_or(started, |entry| entry.at));
        let elapsed = finished
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
            .saturating_sub(started)
            .max(0);
        let mut state = serializer.serialize_struct("Node", 17)?;
        state.serialize_field("node_id", &self.id())?;
        state.serialize_field("parent_id", &self.parent())?;
        state.serialize_field("children", self.children())?;
        state.serialize_field("turn_id", self.turn_id())?;
        state.serialize_field("by_turn", &self.by_turn())?;
        state.serialize_field("model", &self.latest_model_reply().and_then(Context::model))?;
        state.serialize_field("tool", &self.spawn().map(Spawn::tool))?;
        state.serialize_field("call_id", &self.spawn().and_then(Spawn::call_id))?;
        state.serialize_field("phase", &self.phase())?;
        state.serialize_field("outcome", &self.outcome())?;
        state.serialize_field("waiting_for", &waiting)?;
        state.serialize_field("background", &self.spawn().is_some_and(Spawn::is_detached))?;
        state.serialize_field("pending_count", &self.pending().len())?;
        state.serialize_field("created_at", &self.created_at())?;
        state.serialize_field("started_at_ms", &started)?;
        state.serialize_field("finished_at_ms", &finished)?;
        state.serialize_field("elapsed_ms", &elapsed)?;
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
    nodes: BTreeMap<NodeId, Node>,
}

impl TaskSnapshot {
    pub fn new(nodes: Vec<Node>) -> Self {
        Self {
            nodes: nodes.into_iter().map(|node| (node.id(), node)).collect(),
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

    pub fn into_subtree(mut self, root: Option<NodeId>) -> Result<Vec<Node>> {
        let Some(id) = root else {
            return Ok(self.nodes.into_values().collect());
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
            .filter_map(|id| self.nodes.remove(&id))
            .collect())
    }
}
