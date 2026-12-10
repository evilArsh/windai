use crate::context::{Context, Kind};
use crate::tree::{Node, NodeId, Phase, Spawn};
use std::collections::{BTreeMap, HashSet};

pub fn fold(entries: Vec<Context>) -> Vec<Node> {
    let mut nodes = BTreeMap::<NodeId, Node>::new();
    let mut anchors = HashSet::new();
    for mut entry in entries {
        let id = entry.node;
        match entry.data {
            Kind::Spawn { parent, data } => {
                if nodes.contains_key(&id) {
                    continue;
                }
                let mut node = Node::new(id, parent, Phase::Idle);
                if let Some(parent_id) = parent {
                    let Some(parent) = nodes.get_mut(&parent_id) else {
                        log::warn!("[log] spawn of node {id} without parent {parent_id}");
                        continue;
                    };
                    if data.as_ref().is_some_and(Spawn::is_call) {
                        node.set_anchor(parent.anchor().map(str::to_owned));
                    }
                    parent.push_child(id);
                }
                node.set_spawn(data.map(consumed));
                node.mark_started();
                nodes.insert(id, node);
            }
            Kind::Fork { from, upto } => {
                if !nodes
                    .get(&id)
                    .is_some_and(|node| node.parent() == Some(from))
                {
                    continue;
                }
                let Some(parent) = nodes.get(&from) else {
                    continue;
                };
                let entries = parent.contexts().entries();
                let Some(end) = entries
                    .iter()
                    .position(|context| context.id == upto && anchors.contains(&upto))
                else {
                    log::warn!("[log] fork target {upto} of node {id} is missing");
                    continue;
                };
                let prefix = entries[..end].to_vec();
                if let Some(node) = nodes.get_mut(&id) {
                    node.extend_contexts(prefix);
                }
            }
            Kind::Message { ref data, .. } | Kind::Prompt { ref data } if data.role.is_system() => {
                if let Some(node) = nodes.get_mut(&id) {
                    node.push_context(entry);
                }
            }
            Kind::Message { ref data, .. } => {
                let Some(node) = nodes.get_mut(&id) else {
                    continue;
                };
                if data.role.is_user() {
                    entry.parent_id = None;
                    anchors.insert(entry.id.clone());
                    // backfill the previous task first so later scans only cover the current one
                    node.contexts_mut().backfill();
                } else if !entry
                    .parent_id
                    .as_ref()
                    .is_some_and(|id| anchors.contains(id))
                {
                    continue;
                }
                if node.spawn().is_some_and(Spawn::is_call) && data.role.is_assistant() {
                    node.set_anchor(entry.parent_id.clone());
                }
                node.push_context(entry);
            }
            _ => (),
        }
    }
    nodes
        .into_values()
        .map(|mut node| {
            settle(&mut node);
            node
        })
        .collect()
}

fn consumed(mut spawn: Spawn) -> Spawn {
    match &mut spawn {
        Spawn::ModelRun(run) => {
            run.input.clear();
            run.fork = false;
        }
        Spawn::ToolCall(call) => {
            call.call_params = None;
            call.fork = false;
            call.suspended = false;
        }
    }
    spawn
}

fn settle(node: &mut Node) {
    node.contexts_mut().backfill();
    let done = node
        .contexts()
        .last_message()
        .is_some_and(|(message, reason)| reason.is_end() && !message.role.is_user());
    node.set_phase(if done { Phase::Done } else { Phase::Aborted });
    node.set_delivered(true);
}
