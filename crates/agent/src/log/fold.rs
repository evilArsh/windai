use crate::context::{Context, Kind, StopReason};
use crate::tools::ToolId;
use crate::tree::{Node, NodeId, Phase, Spawn, SpawnTarget};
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
                let mut node = Node::new(id, parent, Phase::Idle, entry.at);
                if let Some(parent_id) = parent {
                    let Some(parent) = nodes.get_mut(&parent_id) else {
                        log::warn!("[log] spawn of node {id} without parent {parent_id}");
                        continue;
                    };
                    node.set_anchor(entry.parent_id.filter(|id| anchors.contains(id)));
                    parent.push_child(id);
                }
                node.set_spawn(data.map(consumed));
                node.mark_started();
                nodes.insert(id, node);
            }
            Kind::Fork { from, upto } => {
                if nodes
                    .get(&id)
                    .is_none_or(|node| node.parent() != Some(from))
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
            Kind::Prompt { .. } => {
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
                } else if !data.role.is_system()
                    && !entry
                        .parent_id
                        .as_ref()
                        .is_some_and(|id| anchors.contains(id))
                {
                    continue;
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
    match &mut spawn.target {
        SpawnTarget::Model { input, .. } => input.clear(),
        SpawnTarget::Tool { params, .. } => *params = None,
    }
    spawn.options.fork = false;
    spawn.options.approval = false;
    spawn
}

fn settle(node: &mut Node) {
    if node.parent().is_none()
        && let Some(model) = node
            .contexts()
            .latest_reply(node.id())
            .and_then(Context::model)
        && let Some(tool) = ToolId::model(&model.source, &model.name).declared_name()
    {
        node.set_tool(tool);
    }
    node.restore_child_order();
    node.contexts_mut().backfill();
    let done = node
        .task_output()
        .and_then(Context::stop_reason)
        .is_some_and(|reason| reason != StopReason::Aborted);
    node.set_phase(if done { Phase::Done } else { Phase::Aborted });
    node.set_delivered(true);
}

#[cfg(test)]
mod tests {
    use super::fold;
    use crate::context::{Context, StopReason};
    use crate::tools::{CallOptions, Mode};
    use crate::tree::{Phase, Spawn, SpawnTarget};
    use ai::{Content, Message, Role};
    use serde_json::json;

    #[test]
    fn invalid_forks_and_duplicate_spawns_preserve_the_original_parent_and_history() {
        let prompt = Context::prompt(
            1,
            Message::new(Role::System, vec![Content::new_text("prefix")]),
        )
        .unwrap();
        let user = Context::message(
            1,
            Message::new(Role::User, vec![Content::new_text("first")]),
        );
        let mut answer = Context::message(
            1,
            Message::new(Role::Assistant, vec![Content::new_text("done")]),
        );
        answer.parent_id = Some(user.id.clone());
        let next = Context::message(1, Message::new(Role::User, vec![Content::new_text("next")]));
        let nodes = fold(vec![
            Context::spawn(1, None, None),
            prompt.clone(),
            user.clone(),
            answer.clone(),
            next.clone(),
            Context::spawn(2, Some(1), None),
            Context::spawn(3, Some(1), None),
            Context::spawn(2, Some(3), None),
            Context::fork(2, 1, &answer.id),
            Context::fork(2, 1, "missing"),
            Context::fork(3, 1, &next.id),
            Context::fork(2, 3, &user.id),
        ]);
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].children(), &[2, 3]);
        assert_eq!(nodes[1].parent(), Some(1));
        assert!(nodes[1].contexts().is_empty());
        assert!(nodes[2].children().is_empty());
        let inherited = nodes[2].contexts().entries();
        assert_eq!(inherited.len(), 3);
        assert_eq!(inherited[0].id, prompt.id);
        assert_eq!(inherited[1].id, user.id);
        assert_eq!(inherited[2].id, answer.id);
    }

    #[test]
    fn recovered_spawns_keep_routing_metadata_and_consume_one_time_inputs() {
        let options = CallOptions {
            mode: Mode::Background,
            fork: true,
            approval: true,
        };
        let model = Spawn {
            tool: "model".into(),
            options,
            target: SpawnTarget::Model {
                call_id: Some("run".into()),
                input: vec![Content::new_text("input")],
            },
        };
        let tool = Spawn {
            tool: "tool".into(),
            options,
            target: SpawnTarget::Tool {
                call_id: "call".into(),
                params: Some(json!({"x": 1})),
            },
        };
        let nodes = fold(vec![
            Context::spawn(1, None, Some(model)),
            Context::spawn(2, Some(1), Some(tool)),
        ]);
        let model = nodes[0].spawn().unwrap();
        let tool = nodes[1].spawn().unwrap();
        assert!(matches!(&model.target, SpawnTarget::Model { input, .. } if input.is_empty()));
        assert!(matches!(
            tool.target,
            SpawnTarget::Tool { params: None, .. }
        ));
        for (spawn, name, id) in [(model, "model", "run"), (tool, "tool", "call")] {
            assert_eq!(spawn.tool(), name);
            assert_eq!(spawn.call_id(), Some(id));
            assert!(spawn.is_detached());
            assert!(!spawn.options.fork);
            assert!(!spawn.options.approval);
        }
    }

    #[test]
    fn a_result_in_the_next_task_cannot_answer_the_previous_tasks_call() {
        let user = || Context::message(1, Message::new(Role::User, vec![]));
        let call = |task: &Context| {
            let mut entry = Context::message_with(
                1,
                Message::new(
                    Role::Assistant,
                    vec![Content::new_tool_req("shared", "tool", None::<String>)],
                ),
                StopReason::ToolCalls,
            );
            entry.parent_id = Some(task.id.clone());
            entry
        };
        let first = user();
        let second = user();
        let first_call = call(&first);
        let second_call = call(&second);
        let mut result = Context::message(
            1,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("shared", json!("done"))],
            ),
        );
        result.parent_id = Some(second.id.clone());

        let nodes = fold(vec![
            Context::spawn(1, None, None),
            first.clone(),
            first_call,
            second.clone(),
            second_call,
            result.clone(),
        ]);
        let history = nodes[0].contexts().entries();
        assert_eq!(history.len(), 6);
        assert_eq!(history[2].stop_reason(), Some(StopReason::Aborted));
        assert_eq!(history[2].parent_id.as_deref(), Some(first.id.as_str()));
        assert_eq!(history[3].id, second.id);
        assert_eq!(history[5].id, result.id);
        assert_eq!(nodes[0].phase(), Phase::Aborted);
        assert!(nodes[0].task_result().output.is_none());
    }

    #[test]
    fn only_a_terminal_assistant_reply_finishes_a_task() {
        for (role, reason, phase) in [
            (Role::User, StopReason::End, Phase::Aborted),
            (Role::Assistant, StopReason::End, Phase::Done),
            (Role::Assistant, StopReason::Aborted, Phase::Aborted),
            (Role::Assistant, StopReason::ToolCalls, Phase::Aborted),
            (Role::Tool, StopReason::End, Phase::Aborted),
            (Role::Tool, StopReason::Aborted, Phase::Aborted),
        ] {
            let user = Context::message(1, Message::new(Role::User, vec![]));
            let mut last = Context::message_with(1, Message::new(role, vec![]), reason);
            if !role.is_user() {
                last.parent_id = Some(user.id.clone());
            }
            let nodes = fold(vec![
                Context::spawn(1, None, None),
                user,
                last.clone(),
                Context::prompt(1, Message::new(Role::System, vec![])).unwrap(),
                Context::phase(1, Phase::Idle),
                Context::fault(1, "trailing fault"),
            ]);
            assert_eq!(nodes[0].phase(), phase, "{role:?} {reason:?}");
            assert_eq!(
                nodes[0].contexts().last_message(),
                Some((last.message_data().unwrap(), reason))
            );
            assert!(nodes[0].delivered());
        }
    }
}
