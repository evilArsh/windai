use crate::context::{Context, Kind, StopReason};
use crate::tree::{ModelRun, Node, NodeId, Phase, Spawn, ToolCall};
use ai::{Content, Message, Role};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

pub fn fold(entries: Vec<Context>) -> Vec<Node> {
    let mut nodes: BTreeMap<NodeId, Node> = BTreeMap::new();
    for entry in entries {
        if !entry.persist() {
            continue;
        }
        let spawn = matches!(entry.data, Kind::Spawn { .. });
        let fork = matches!(entry.data, Kind::Fork { .. });
        if spawn {
            if let Kind::Spawn { parent, data } = entry.data {
                if let Some(parent) = parent
                    && !nodes.contains_key(&parent)
                {
                    log::warn!("[log] spawn of node {} without parent {parent}", entry.node);
                    continue;
                }
                let mut node = Node::new(entry.node, parent, Phase::Done);
                node.set_spawn(data.map(consumed));
                node.set_logged(Some(true));
                if let Some(parent) = parent
                    && let Some(parent) = nodes.get_mut(&parent)
                {
                    parent.push_child(entry.node);
                }
                nodes.insert(entry.node, node);
            }
        } else if fork {
            if let Kind::Fork { from, upto } = &entry.data {
                let Some(parent) = nodes.get(from) else {
                    log::warn!("[log] fork of node {} without parent {from}", entry.node);
                    continue;
                };
                let Some(index) = parent
                    .contexts()
                    .entries()
                    .iter()
                    .position(|context| &context.id == upto)
                else {
                    log::warn!("[log] fork target {upto} of node {} is missing", entry.node);
                    continue;
                };
                let prefix = parent.contexts().entries()[..index].to_vec();
                if let Some(node) = nodes.get_mut(&entry.node) {
                    node.extend_contexts(prefix);
                }
            }
        } else if let Some(node) = nodes.get_mut(&entry.node) {
            if entry.facts() {
                node.push_context(entry);
            }
        } else {
            log::warn!("[log] context for unknown node ignored: {}", entry.node);
        }
    }
    let mut nodes: Vec<Node> = nodes.into_values().collect();
    for node in &mut nodes {
        settle(node);
    }
    nodes
}

fn consumed(spawn: Spawn) -> Spawn {
    match spawn {
        Spawn::ModelRun(run) => Spawn::ModelRun(ModelRun {
            input: Vec::new(),
            fork: false,
            ..run
        }),
        Spawn::ToolCall(call) => Spawn::ToolCall(ToolCall {
            call_params: None,
            fork: false,
            suspended: false,
            ..call
        }),
    }
}

fn settle(node: &mut Node) {
    backfill(node);
    let phase = phase_of(node);
    node.set_phase(phase);
    node.set_job(None);
    node.clear_pending();
    node.set_delivered(true);
}

fn phase_of(node: &Node) -> Phase {
    let Some((message, stop_reason)) = node.contexts().last_message() else {
        return Phase::Aborted;
    };
    match stop_reason {
        StopReason::Error => Phase::Failed,
        StopReason::Aborted => Phase::Aborted,
        StopReason::End if message.role.is_user() => Phase::Aborted,
        StopReason::End => Phase::Done,
    }
}

fn backfill(node: &mut Node) {
    let id = node.id();
    let mut requests: Vec<&str> = Vec::new();
    let mut answered: HashSet<&str> = HashSet::new();
    for context in node.contexts().entries() {
        if let Kind::Message { data, .. } = &context.data {
            for content in &data.content {
                match content {
                    Content::ToolCallReq { call_id, .. } => requests.push(call_id),
                    Content::ToolCallRes { call_id, .. } => {
                        answered.insert(call_id);
                    }
                    _ => (),
                }
            }
        }
    }
    let missing: Vec<Content> = requests
        .into_iter()
        .filter(|call_id| !answered.contains(call_id))
        .map(|call_id| Content::new_tool_result(call_id, Value::String("interrupted".into())))
        .collect();
    if missing.is_empty() {
        return;
    }
    let message = Message::new(Role::Tool, missing);
    node.push_context(Context::message_with(id, message, StopReason::Aborted));
}
