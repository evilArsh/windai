use crate::context::{Context, Kind, StopReason};
use crate::tools::ToolId;
use crate::tree::{Node, NodeId, Phase, Turn};
use std::collections::BTreeMap;

pub fn fold(entries: impl IntoIterator<Item = Context>) -> Vec<Node> {
    let mut nodes = BTreeMap::<NodeId, Node>::new();
    for entry in entries {
        let id = entry.node;
        match entry.data {
            Kind::Spawn { parent, data } => {
                if nodes.contains_key(&id) {
                    continue;
                }
                let turn = Turn::new(entry.turn_id, entry.by_turn);
                let mut node = Node::new(id, parent, entry.at, turn, data);
                if let Some(parent_id) = parent {
                    let Some(parent) = nodes.get_mut(&parent_id) else {
                        log::warn!("[log] spawn of node {id} without parent {parent_id}");
                        continue;
                    };
                    node.inherit(parent);
                    parent.push_child(id);
                }
                nodes.insert(id, node);
            }
            Kind::Prompt { .. } | Kind::Message { .. } => {
                let Some(node) = nodes.get_mut(&id) else {
                    continue;
                };
                node.restore_context(entry);
            }
            _ => (),
        }
    }
    nodes.into_values().map(settle).collect()
}

fn settle(mut node: Node) -> Node {
    if node.parent().is_none()
        && let Some(model) = node
            .contexts()
            .entries()
            .iter()
            .rev()
            .find_map(Context::model)
    {
        node.set_root_model(Some(ToolId::model(&model.source, &model.name)));
    }
    let done = node
        .turn_output()
        .and_then(Context::stop_reason)
        .is_some_and(|reason| reason != StopReason::Aborted);
    node.set_phase(if done { Phase::Done } else { Phase::Aborted });
    node
}

#[cfg(test)]
mod tests {
    use super::fold;
    use crate::context::{Context, Kind, ModelId, StopReason, TurnId};
    use crate::tools::{CallOptions, Mode, ToolId};
    use crate::tree::{NodeId, Phase, SpawnInfo};
    use ai::{Content, Message, Role};
    use serde_json::json;
    use std::sync::Arc;

    fn root(turn: &TurnId) -> Context {
        Context::new(
            1,
            turn.clone(),
            Kind::Spawn {
                parent: None,
                data: None,
            },
        )
    }

    fn message(turn: &TurnId, role: Role) -> Context {
        Context::new(1, turn.clone(), Kind::message(Message::new(role, vec![])))
    }

    #[test]
    fn root_uses_the_last_accepted_model_even_without_a_reply() {
        let tagged = |turn: &TurnId, role, name: &str| {
            let mut entry = message(turn, role);
            if let Kind::Message { model, .. } = &mut entry.data {
                *model = Some(ModelId {
                    source: "demo".into(),
                    name: name.into(),
                });
            }
            entry
        };
        let first = TurnId::generate();
        let next = TurnId::generate();
        let nodes = fold([
            root(&first),
            tagged(&first, Role::User, "first"),
            tagged(&first, Role::Assistant, "first"),
            tagged(&next, Role::User, "next"),
            tagged(&TurnId::generate(), Role::Assistant, "orphan"),
        ]);
        let root = &nodes[0];
        assert_eq!(root.spawn().unwrap().tool, ToolId::model("demo", "next"));
        assert_eq!(root.latest_model_reply().unwrap().turn_id, first);
        assert_eq!(root.turn_id(), &next);
        assert_eq!(root.phase(), Phase::Aborted);
    }

    fn fork(node: NodeId, parent: NodeId, turn: &TurnId) -> Context {
        let mut entry = Context::new(
            node,
            TurnId::generate(),
            Kind::Spawn {
                parent: Some(parent),
                data: Some(Arc::new(SpawnInfo {
                    tool: ToolId::model("demo", "model"),
                    options: CallOptions {
                        fork: true,
                        ..Default::default()
                    },
                    call_id: Some(format!("call-{node}")),
                })),
            },
        );
        entry.by_turn = Some(turn.clone());
        entry
    }

    #[test]
    fn invalid_forks_and_duplicate_spawns_preserve_the_original_parent_and_history() {
        let first = TurnId::generate();
        let second = TurnId::generate();
        let prompt = message(&first, Role::System);
        let user = message(&first, Role::User);
        let mut answer = message(&first, Role::Assistant);
        if let Kind::Message { model, .. } = &mut answer.data {
            *model = Some(ModelId {
                source: "demo".into(),
                name: "parent".into(),
            });
        }
        let next = message(&second, Role::User);
        let nodes = fold(vec![
            root(&first),
            prompt.clone(),
            user.clone(),
            answer.clone(),
            next,
            fork(2, 1, &TurnId::generate()),
            fork(3, 1, &second),
            fork(2, 3, &first),
            fork(4, 3, &first),
        ]);
        assert_eq!(nodes.len(), 4);
        assert_eq!(nodes[0].children(), &[2, 3]);
        assert_eq!(nodes[1].parent(), Some(1));
        assert!(nodes[1].contexts().is_empty());
        assert_eq!(nodes[2].children(), &[4]);
        assert!(nodes[3].contexts().is_empty());
        let inherited = nodes[2].contexts().entries();
        assert_eq!(inherited.len(), 3);
        assert_eq!(inherited[0].id, prompt.id);
        assert_eq!(inherited[1].id, user.id);
        assert_eq!(inherited[2].id, answer.id);
        assert_eq!(nodes[0].latest_model_reply().unwrap().id, answer.id);
        assert!(nodes[2].latest_model_reply().is_none());
        assert!(
            serde_json::to_value(&nodes[2])
                .unwrap()
                .get("model")
                .is_none()
        );
        assert!(nodes[2].turn_output().is_none());
        assert_eq!(nodes[2].phase(), Phase::Aborted);
    }

    #[test]
    fn spawn_records_keep_routing_metadata_and_exclude_one_time_inputs() {
        let options = CallOptions {
            mode: Mode::Background,
            fork: false,
            approval: true,
        };
        let model = SpawnInfo {
            tool: ToolId::model("demo", "model"),
            options,
            call_id: Some("run".into()),
        };
        let tool = SpawnInfo {
            tool: ToolId::new("mcp", "demo", "test", "tool"),
            options,
            call_id: Some("call".into()),
        };
        let entries = vec![
            Context::new(
                1,
                TurnId::generate(),
                Kind::Spawn {
                    parent: None,
                    data: Some(Arc::new(model)),
                },
            ),
            Context::new(
                2,
                TurnId::generate(),
                Kind::Spawn {
                    parent: Some(1),
                    data: Some(Arc::new(tool)),
                },
            ),
        ];
        let log = serde_json::to_string(&entries).unwrap();
        assert!(!log.contains("params") && !log.contains("input"));
        let nodes = fold(serde_json::from_str::<Vec<Context>>(&log).unwrap());
        let model = nodes[0].spawn().unwrap();
        let tool = nodes[1].spawn().unwrap();
        assert!(model.tool.is_model());
        assert!(!tool.tool.is_model());
        for (spawn, name, id) in [(model, "model", "run"), (tool, "tool", "call")] {
            assert_eq!(spawn.tool.tool_name, name);
            assert_eq!(spawn.call_id(), Some(id));
            assert!(spawn.is_detached());
        }
    }

    #[test]
    fn a_result_in_the_next_turn_cannot_answer_the_previous_turns_call() {
        let call = |turn: &TurnId| {
            Context::new(
                1,
                turn.clone(),
                Kind::message_with(
                    Message::new(
                        Role::Assistant,
                        vec![Content::new_tool_req("shared", "tool", None::<String>)],
                    ),
                    StopReason::ToolCalls,
                ),
            )
        };
        let first = TurnId::generate();
        let second = TurnId::generate();
        let result = Context::new(
            1,
            second.clone(),
            Kind::message(Message::new(
                Role::Tool,
                vec![Content::new_tool_result("shared", json!("done"))],
            )),
        );
        let nodes = fold(vec![
            root(&first),
            message(&first, Role::User),
            call(&first),
            message(&second, Role::User),
            call(&second),
            result.clone(),
        ]);
        let history = nodes[0].contexts().entries();
        assert_eq!(history.len(), 5);
        assert_eq!(history[1].turn_id, first);
        assert_eq!(history[2].turn_id, second);
        assert_eq!(history[4].id, result.id);
        let body = nodes[0].contexts().messages();
        assert_eq!(body.len(), 4);
        assert!(body[0].role.is_user() && body[1].role.is_user());
        assert_eq!(body[3], *result.message_data().unwrap());
        assert_eq!(nodes[0].phase(), Phase::Aborted);
        assert!(nodes[0].task_result().output.is_none());
    }

    #[test]
    fn rejected_records_do_not_split_a_tool_batch() {
        let turn = TurnId::generate();
        let user = message(&turn, Role::User);
        let request = Context::new(
            1,
            turn.clone(),
            Kind::message_with(
                Message::new(
                    Role::Assistant,
                    vec![Content::new_tool_req("call", "tool", None::<String>)],
                ),
                StopReason::ToolCalls,
            ),
        );
        let result = Context::new(
            1,
            turn.clone(),
            Kind::message(Message::new(
                Role::Tool,
                vec![Content::new_tool_result("call", json!("done"))],
            )),
        );
        let mut wrong_origin = message(&TurnId::generate(), Role::User);
        wrong_origin.by_turn = Some(TurnId::generate());
        let nodes = fold([
            root(&turn),
            user.clone(),
            request,
            user,
            wrong_origin,
            message(&TurnId::generate(), Role::Assistant),
            result.clone(),
            message(&turn, Role::Assistant),
            message(&turn, Role::User),
        ]);
        let history = nodes[0].current_turn();
        assert_eq!(history.len(), 4);
        assert_eq!(history[2].id, result.id);

        assert_eq!(nodes[0].contexts().messages().len(), 4);
        assert_eq!(nodes[0].phase(), Phase::Done);
    }

    #[test]
    fn a_queued_user_survives_a_partial_or_missing_tool_batch() {
        let turn = TurnId::generate();
        let calls =
            ["saved", "missing"].map(|id| Content::new_tool_req(id, "tool", None::<String>));
        let request = Context::new(
            1,
            turn.clone(),
            Kind::message_with(
                Message::new(Role::Assistant, calls.to_vec()),
                StopReason::ToolCalls,
            ),
        );
        let result = Context::new(
            1,
            turn.clone(),
            Kind::message(Message::new(
                Role::Tool,
                vec![Content::new_tool_result("saved", json!("ok"))],
            )),
        );
        let queued = message(&turn, Role::User);
        for saved in [
            vec![request.clone(), result.clone()],
            vec![request],
            vec![result],
            vec![],
        ] {
            let mut records = vec![root(&turn), message(&turn, Role::User)];
            records.extend(saved);
            records.extend([
                message(&turn, Role::System),
                queued.clone(),
                message(&turn, Role::Assistant),
            ]);
            let nodes = fold(records.iter().cloned());
            let history = nodes[0].current_turn();
            assert!(
                history
                    .iter()
                    .map(|e| &e.id)
                    .eq(records[1..].iter().map(|e| &e.id))
            );
            let body = nodes[0].contexts().messages();
            assert!(body.iter().map(|msg| msg.role).eq([
                Role::User,
                Role::System,
                Role::User,
                Role::Assistant
            ]));
            assert_eq!(nodes[0].phase(), Phase::Done);
        }
    }

    #[test]
    fn a_child_rejects_inputs_and_outputs_with_a_different_dispatch_turn() {
        let dispatch = TurnId::generate();
        let spawn = fork(2, 1, &dispatch);
        let turn = spawn.turn_id.clone();
        let child_message = |role, by_turn| {
            let mut entry = message(&turn, role);
            entry.node = 2;
            entry.by_turn = by_turn;
            entry
        };
        let user = child_message(Role::User, Some(dispatch.clone()));
        let reply = child_message(Role::Assistant, Some(dispatch.clone()));
        let nodes = fold(vec![
            root(&dispatch),
            message(&dispatch, Role::User),
            spawn,
            child_message(Role::User, None),
            user.clone(),
            child_message(Role::Assistant, None),
            reply.clone(),
        ]);
        assert_eq!(nodes[1].turn().id(), &turn);
        assert_eq!(nodes[1].turn().by(), Some(&dispatch));
        assert_eq!(nodes[1].current_turn()[0].id, user.id);
        assert_eq!(nodes[1].turn_output().unwrap().id, reply.id);
    }

    #[test]
    fn only_a_terminal_assistant_reply_finishes_a_turn() {
        for (role, reason, phase) in [
            (Role::User, StopReason::End, Phase::Aborted),
            (Role::Assistant, StopReason::End, Phase::Done),
            (Role::Assistant, StopReason::Aborted, Phase::Aborted),
            (Role::Assistant, StopReason::ToolCalls, Phase::Aborted),
            (Role::Tool, StopReason::End, Phase::Aborted),
            (Role::Tool, StopReason::Aborted, Phase::Aborted),
        ] {
            let turn = TurnId::generate();
            let last = Context::new(
                1,
                if role.is_user() {
                    TurnId::generate()
                } else {
                    turn.clone()
                },
                Kind::message_with(Message::new(role, vec![]), reason),
            );
            let nodes = fold(vec![
                root(&turn),
                message(&turn, Role::User),
                last.clone(),
                message(&turn, Role::System),
                Context::new(1, turn.clone(), Kind::Phase { to: Phase::Idle }),
                Context::new(
                    1,
                    turn,
                    Kind::Fault {
                        error: "trailing fault".into(),
                    },
                ),
            ]);
            assert_eq!(nodes[0].phase(), phase, "{role:?} {reason:?}");
            assert_eq!(nodes[0].contexts().last_message().unwrap().id, last.id);
        }
    }
}
