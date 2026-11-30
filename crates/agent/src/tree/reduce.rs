use super::{
    JobId, Node, NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
    has_tool_calls,
};
use crate::tools::stored_request;
use crate::tools::{CallDecision, PlannedCall, ToolPlan};
use serde_json::{Value, json};
use std::collections::HashSet;
use wind_ai::{Content, Message, Role};

impl Tree {
    pub fn reduce(&mut self, event: Event) -> Vec<Effect> {
        if matches!(event, Event::Partial { .. }) {
            return self.reduce_inner(event);
        }
        let before = self.is_quiescent();
        let mut effects = self.reduce_inner(event);
        if !before
            && self.is_quiescent()
            && let Some(root) = self.root()
        {
            effects.push(Effect::Publish(TreeEvent::Sealed { root }));
        }
        effects
    }

    fn reduce_inner(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Enqueue { node, input } => {
                if has_tool_calls(&input) {
                    return Vec::new();
                }
                let mut effects = Vec::new();
                let node = match node.filter(|id| self.node(*id).is_some()) {
                    Some(node) => node,
                    None => match self.root() {
                        Some(root) => root,
                        None => {
                            let Some(root) =
                                self.insert_node(None, Phase::Done, None, None, None, false, false)
                            else {
                                return Vec::new();
                            };
                            effects.push(Effect::Publish(TreeEvent::NodeCreated {
                                node: root,
                                parent: None,
                            }));
                            root
                        }
                    },
                };
                let Some(current) = self.node_mut(node) else {
                    log::warn!("[tree] enqueue for unknown node ignored: {node}");
                    return effects;
                };
                current.push_pending(input);
                if !current.phase().is_terminal() {
                    return effects;
                }
                effects.extend(self.resume(node));
                effects
            }

            Event::Approve { node, task_id } => {
                if !self.accepts_approval(node, &task_id) {
                    return Vec::new();
                }
                self.start_round(node)
            }
            Event::Deny {
                node,
                task_id,
                reason,
            } => {
                if self.accepts_approval(node, &task_id) {
                    self.fail_node(node, reason)
                } else {
                    Vec::new()
                }
            }

            Event::Abort { node } => {
                let Some(phase) = self.node(node).map(|node| node.phase()) else {
                    return Vec::new();
                };
                if phase.is_terminal() {
                    return Vec::new();
                }
                let mut effects = Vec::new();
                for id in self.subtree_post_order(node) {
                    effects.extend(self.abort_node(id));
                }
                effects.extend(self.reenter_parent_if_ready(node));
                effects
            }

            Event::Completed {
                node,
                job,
                result,
                plan,
            } => {
                if !self.accepts_job(node, job) {
                    return vec![];
                }
                if !plan_matches(&result, &plan) {
                    return self.fail_node(node, "tool plan does not match result call IDs".into());
                }
                if plan.calls.is_empty() {
                    self.finish_node(node, result, Phase::Done, None)
                } else {
                    self.dispatch_plan(node, result, plan)
                }
            }

            Event::Failed { node, job, error } => {
                if job.is_some_and(|job| !self.accepts_job(node, job)) {
                    return vec![];
                }
                let Some(current) = self.node(node) else {
                    return vec![];
                };
                if !current.phase().is_running() {
                    return Vec::new();
                }
                self.fail_node(node, error)
            }

            Event::Partial { node, job, delta } => {
                if self.accepts_job(node, job) {
                    vec![Effect::Publish(TreeEvent::Partial { node, delta })]
                } else {
                    Vec::new()
                }
            }

            Event::Recovered { node } => {
                let Some(current) = self.node(node) else {
                    return Vec::new();
                };
                if current.job().is_some() {
                    return Vec::new();
                }
                if current.phase().is_suspended() {
                    return match approval_request(current) {
                        Ok(event) => vec![Effect::Publish(event)],
                        Err(error) => self.fail_node(node, error),
                    };
                }
                if current.phase().is_running() {
                    if current.task_pending().is_empty() {
                        return self.fail_node(node, "recovered job input is missing".into());
                    }
                    return self.start_round(node);
                }
                let mut effects = self.reenter_parent_if_ready(node);
                effects.extend(self.resume(node));
                effects
            }
        }
    }

    fn accepts_job(&self, node: NodeId, job: JobId) -> bool {
        self.node(node)
            .is_some_and(|node| node.phase().is_running() && node.job() == Some(job))
    }

    fn accepts_approval(&self, node: NodeId, task_id: &str) -> bool {
        self.node(node)
            .is_some_and(|node| node.phase().is_suspended() && node.task_id() == Some(task_id))
    }

    fn dispatch_plan(&mut self, node: NodeId, result: Message, plan: ToolPlan) -> Vec<Effect> {
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        for message in current.take_task_pending() {
            current.push_context(message);
        }
        current.push_task_pending(result);
        current.set_job(None);
        current.set_phase(Phase::Awaiting);
        current.set_error(None);
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: Phase::Awaiting,
            error: None,
        })];
        for decision in plan.calls {
            match decision {
                CallDecision::Deny { call_id, reason } => {
                    self.push_pending_call_res(node, &call_id, Value::String(reason))
                }
                CallDecision::Allow(call) => effects.extend(self.spawn(node, call, false)),
                CallDecision::Suspend(call) => effects.extend(self.spawn(node, call, true)),
            }
        }
        effects.extend(self.resume(node));
        effects
    }

    fn fail_node(&mut self, node: NodeId, error: String) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        let output = match current.task_id() {
            Some(id) => Message::new(
                Role::Tool,
                vec![Content::new_tool_result(id, Value::String(error.clone()))],
            ),
            None => Message::new(Role::Assistant, vec![Content::new_text(error.clone())]),
        };
        self.finish_node(node, output, Phase::Failed, Some(error))
    }

    fn finish_node(
        &mut self,
        node: NodeId,
        result: Message,
        final_phase: Phase,
        error: Option<String>,
    ) -> Vec<Effect> {
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        current.finish_job(result, final_phase, error.clone());
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: final_phase,
            error,
        })];
        effects.extend(self.reenter_parent_if_ready(node));
        effects.extend(self.resume(node));
        effects
    }

    fn spawn(&mut self, parent: NodeId, call: PlannedCall, suspended: bool) -> Vec<Effect> {
        let detached = call.mode.is_background();
        if detached {
            let status = if suspended {
                "awaits approval"
            } else {
                "is running"
            };
            self.push_pending_call_res(
                parent,
                &call.call_id,
                background_marker(parent, &call.call_id, status),
            );
        }
        let Some(child) = self.insert_node(
            Some(parent),
            if suspended {
                Phase::Suspended
            } else {
                Phase::Running
            },
            Some(call.call_id),
            Some(call.call_name),
            Some(call.input),
            call.fork,
            detached,
        ) else {
            return Vec::new();
        };
        let mut effects = vec![Effect::Publish(TreeEvent::NodeCreated {
            node: child,
            parent: Some(parent),
        })];
        if suspended {
            let Some(current) = self.node_mut(child) else {
                return effects;
            };
            for message in current.take_pending() {
                current.push_task_pending(message);
            }
            match approval_request(current) {
                Ok(event) => {
                    effects.push(Effect::Publish(TreeEvent::PhaseChanged {
                        node: child,
                        to: Phase::Suspended,
                        error: None,
                    }));
                    effects.push(Effect::Publish(event));
                }
                Err(error) => effects.extend(self.fail_node(child, error)),
            }
        } else {
            effects.extend(self.start_round(child));
        }
        effects
    }

    fn push_pending_call_res(&mut self, node: NodeId, call_id: &str, content: Value) {
        let Some(current) = self.node_mut(node) else {
            return;
        };
        current.push_task_pending(Message::new(
            Role::Tool,
            vec![Content::new_tool_result(call_id, content)],
        ));
    }

    fn resume(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return Vec::new();
        };
        if current.phase().is_suspended() {
            return Vec::new();
        }
        let mut effects = self.collect_results(node);
        let Some(current) = self.node(node) else {
            return effects;
        };
        if current.phase().is_running() || current.result().is_some() {
            return effects;
        }
        if current.phase().is_awaiting() {
            let ready = current.task_pending().iter().flat_map(call_ids).all(|id| {
                current.task_pending().iter().flat_map(|message| &message.content).any(|content| {
                    matches!(content, Content::ToolCallRes { call_id, .. } if call_id == id)
                })
            });
            if !ready || !self.all_children_terminal(node) {
                return effects;
            }
        }
        effects.extend(self.start_round(node));
        effects
    }

    fn collect_results(&mut self, parent: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(parent) else {
            return Vec::new();
        };
        let children = current.children().to_vec();
        let mut effects = Vec::new();
        for child in children {
            let Some(current) = self.node(child) else {
                continue;
            };
            if current.delivered() || !current.phase().is_terminal() || current.result().is_none() {
                continue;
            }
            let detached = current.detached();
            let matches_call = self.node(parent).is_some_and(|parent| {
                parent.phase().is_awaiting()
                    && parent
                        .task_pending()
                        .iter()
                        .flat_map(call_ids)
                        .any(|id| current.task_id() == Some(id))
            });
            if !detached && !matches_call {
                continue;
            }
            let result = self.node_mut(child).and_then(|child| child.take_result());
            if let Some(result) = result
                && let Some(parent) = self.node_mut(parent)
            {
                if detached {
                    parent.push_pending(result.to_text_content(Role::User));
                } else {
                    parent.push_task_pending(result);
                }
            }
            effects.extend(self.start_round(child));
        }
        effects
    }

    fn start_round(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        if current.result().is_some() || current.job().is_some() {
            return Vec::new();
        }
        if current.task_pending().is_empty() {
            for message in current.take_pending() {
                current.push_task_pending(message);
            }
        }
        if current.task_pending().is_empty() {
            return Vec::new();
        }
        let job = self.next_job_id();
        if let Some(current) = self.node_mut(node) {
            current.set_job(Some(job));
            current.set_phase(Phase::Running);
            current.set_error(None);
        }
        vec![
            Effect::Publish(TreeEvent::PhaseChanged {
                node,
                to: Phase::Running,
                error: None,
            }),
            Effect::Launch { node },
        ]
    }

    fn abort_node(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return Vec::new();
        };
        if current.phase().is_terminal() {
            return Vec::new();
        }
        let children = current.children().to_vec();
        for child in children {
            let Some(current) = self.node_mut(child) else {
                continue;
            };
            if !current.phase().is_terminal() {
                continue;
            }
            let detached = current.detached();
            if let Some(result) = current.take_result()
                && let Some(parent) = self.node_mut(node)
            {
                if detached {
                    parent.push_pending(result.to_text_content(Role::User));
                } else {
                    parent.push_task_pending(result);
                }
            }
        }
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        let tool_task = stored_request(current.task_pending()).is_some();
        if !tool_task {
            let call_ids: Vec<String> = current
                .task_pending()
                .iter()
                .flat_map(call_ids)
                .map(str::to_owned)
                .collect();
            for id in call_ids {
                let answered = current.task_pending().iter().flat_map(|message| &message.content)
                    .any(|content| matches!(content, Content::ToolCallRes { call_id, .. } if call_id == &id));
                if !answered {
                    current.push_task_pending(Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(id, json!("aborted"))],
                    ));
                }
            }
        }
        let output = if tool_task && let Some(task_id) = current.task_id() {
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result(task_id, json!("aborted"))],
            )
        } else {
            Message::new(Role::Assistant, vec![Content::new_text("aborted")])
        };
        let job = current.job();
        current.finish_job(output, Phase::Aborted, None);
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: Phase::Aborted,
            error: None,
        })];
        if let Some(job) = job {
            effects.push(Effect::Stop { node, job });
        }
        effects
    }

    fn reenter_parent_if_ready(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(parent) = self
            .node(child)
            .filter(|node| !node.delivered())
            .and_then(|node| node.parent())
        else {
            return Vec::new();
        };
        self.resume(parent)
    }
}

fn call_ids(message: &Message) -> impl Iterator<Item = &str> {
    message.content.iter().filter_map(|content| match content {
        Content::ToolCallReq { call_id, .. } => Some(call_id.as_str()),
        _ => None,
    })
}

fn plan_matches(result: &Message, plan: &ToolPlan) -> bool {
    let mut ids = HashSet::new();
    call_ids(result).eq(plan.calls.iter().map(CallDecision::call_id))
        && plan.calls.iter().all(|call| ids.insert(call.call_id()))
}

fn approval_request(node: &Node) -> Result<TreeEvent, String> {
    let (Some(task_id), Some(route)) = (node.task_id(), node.route()) else {
        return Err("suspended node is not a tool call".into());
    };
    let args = match stored_request(node.task_pending()) {
        Some((_, _, Some(arguments))) => serde_json::from_str(arguments)
            .map_err(|error| format!("invalid stored tool arguments: {error}"))?,
        Some((_, _, None)) => return Err("missing stored tool arguments".into()),
        None if node.task_pending().is_empty() => {
            return Err("stored approval input is missing".into());
        }
        None => serde_json::to_value(
            node.task_pending()
                .iter()
                .flat_map(|message| &message.content)
                .collect::<Vec<_>>(),
        )
        .map_err(|error| error.to_string())?,
    };
    Ok(TreeEvent::ApprovalRequested {
        node: node.id(),
        task_id: task_id.to_owned(),
        route: route.to_owned(),
        args,
    })
}

fn background_marker(node_id: NodeId, call_id: &str, status: &str) -> Value {
    json!({ "status": format!("the task node {status} in the background. node_id: {node_id}, task_id: {call_id}") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Mode;

    fn text(value: &str) -> Message {
        Message::new(Role::User, vec![Content::new_text(value)])
    }

    fn answer(value: &str) -> Message {
        Message::new(Role::Assistant, vec![Content::new_text(value)])
    }

    fn call(id: &str) -> Message {
        Message::new(
            Role::Assistant,
            vec![Content::ToolCallReq {
                call_id: id.into(),
                call_name: "tool".into(),
                call_arguments: Some("{\"params\":42}".into()),
            }],
        )
    }

    fn planned(id: &str) -> PlannedCall {
        PlannedCall {
            call_id: id.into(),
            call_name: "tool".into(),
            input: vec![Content::ToolCallReq {
                call_id: id.into(),
                call_name: "tool".into(),
                call_arguments: Some(r#"{"params":"a.txt"}"#.into()),
            }],
            mode: Mode::Sync,
            fork: false,
        }
    }

    fn complete(
        tree: &mut Tree,
        node: NodeId,
        result: Message,
        calls: Vec<CallDecision>,
    ) -> Vec<Effect> {
        let job = tree.node(node).unwrap().job().unwrap();
        tree.reduce(Event::Completed {
            node,
            job,
            result,
            plan: ToolPlan { calls },
        })
    }

    #[test]
    fn fork_copies_parent_contexts_and_a_plain_spawn_starts_empty() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        finish(&mut tree, root, answer("history"));
        let history = tree.node(root).unwrap().contexts().to_vec();
        assert_eq!(history.len(), 2);
        enqueue(&mut tree, Some(root), text("fork"));
        let mut requests = call("forked");
        requests.content.extend(call("plain").content);
        let mut forked = planned("forked");
        forked.fork = true;
        complete(
            &mut tree,
            root,
            requests,
            vec![
                CallDecision::Allow(forked),
                CallDecision::Allow(planned("plain")),
            ],
        );

        let children = &tree.node(root).unwrap().children();
        assert_eq!(
            tree.node(children[0]).unwrap().contexts(),
            [history, vec![text("fork")]].concat()
        );
        assert!(tree.node(children[1]).unwrap().contexts().is_empty());
    }

    fn enqueue(tree: &mut Tree, node: Option<NodeId>, input: Message) {
        tree.reduce(Event::Enqueue { node, input });
    }

    fn approve(tree: &mut Tree, node: NodeId, task_id: &str) -> Vec<Effect> {
        tree.reduce(Event::Approve {
            node,
            task_id: task_id.into(),
        })
    }

    fn deny(tree: &mut Tree, node: NodeId, task_id: &str, reason: &str) -> Vec<Effect> {
        tree.reduce(Event::Deny {
            node,
            task_id: task_id.into(),
            reason: reason.into(),
        })
    }

    #[test]
    fn enqueue_on_held_input_keeps_the_approval_input_and_queues() {
        let (mut tree, _, held) = held_tree();
        enqueue(&mut tree, Some(held), call("injected"));
        enqueue(&mut tree, Some(held), text("injected"));
        let held = tree.node(held).unwrap();
        assert_eq!(
            held.task_pending(),
            vec![Message::new(Role::User, planned("held").input)]
        );
        assert_eq!(held.pending(), vec![text("injected")]);
        assert!(held.job().is_none());
    }

    fn finish(tree: &mut Tree, node: NodeId, result: Message) -> Vec<Effect> {
        complete(tree, node, result, vec![])
    }

    fn held_tree() -> (Tree, NodeId, NodeId) {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("work"));
        let root = tree.root().unwrap();
        let effects = complete(
            &mut tree,
            root,
            call("held"),
            vec![CallDecision::Suspend(planned("held"))],
        );
        let child = tree.node(root).unwrap().children()[0];
        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged {node: waiting, to: Phase::Awaiting, ..}),
            Effect::Publish(TreeEvent::NodeCreated {node: created, parent: Some(parent)}),
            Effect::Publish(TreeEvent::PhaseChanged {node: suspended, to: Phase::Suspended, ..}),
            Effect::Publish(TreeEvent::ApprovalRequested {node, task_id, route, args}),
        ] if *waiting == root && *parent == root && *node == child && *created == child && *suspended == child && task_id == "held" && route == "tool" && *args == json!({"params":"a.txt"})));
        (tree, root, child)
    }

    #[test]
    fn approval_naming_a_different_task_is_ignored() {
        let (mut tree, _, child) = held_tree();
        assert!(approve(&mut tree, child, "other").is_empty());
        assert!(deny(&mut tree, child, "other", "stale").is_empty());
        assert!(tree.node(child).unwrap().phase().is_suspended());
        let effects = approve(&mut tree, child, "held");
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect,Effect::Launch{node} if *node == child))
        );
    }

    #[test]
    fn recovered_approval_republishes_stored_args_and_launches_exactly_once() {
        let (tree, root, child) = held_tree();
        let mut restored = Tree::new();
        restored.restore(tree.nodes.into_values().collect());
        assert!(restored.reduce(Event::Recovered { node: root }).is_empty());
        let recovered = restored.reduce(Event::Recovered { node: child });
        assert!(
            matches!(recovered.as_slice(), [Effect::Publish(TreeEvent::ApprovalRequested {node,task_id,route,args})] if *node == child && task_id == "held" && route == "tool" && *args == json!({"params":"a.txt"}))
        );
        enqueue(&mut restored, Some(child), text("inject"));
        let effects = approve(&mut restored, child, "held");
        assert!(
            matches!(effects.as_slice(), [Effect::Publish(TreeEvent::PhaseChanged {to:Phase::Running,..}), Effect::Launch {node}] if *node == child)
        );
        assert_eq!(
            restored.node(child).unwrap().task_pending(),
            vec![Message::new(Role::User, planned("held").input)]
        );
        assert_eq!(
            restored.node(child).unwrap().pending(),
            vec![text("inject")]
        );
        assert!(approve(&mut restored, child, "held").is_empty());
        assert!(deny(&mut restored, child, "held", "stale").is_empty());
        finish(
            &mut restored,
            child,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("held", json!(42))],
            ),
        );
        let child = restored.node(child).unwrap();
        assert_eq!(child.phase(), Phase::Running);
        assert_eq!(child.task_pending(), vec![text("inject")]);
        assert!(child.pending().is_empty());
        assert!(restored.node(root).unwrap().phase().is_running());
    }

    #[test]
    fn denial_and_abort_deliver_errors_without_starting_or_stopping_a_held_job() {
        for abort in [false, true] {
            let (mut tree, root, child) = held_tree();
            let (event, reason) = if abort {
                (Event::Abort { node: child }, "aborted")
            } else {
                (
                    Event::Deny {
                        node: child,
                        task_id: "held".into(),
                        reason: "not allowed".into(),
                    },
                    "not allowed",
                )
            };
            let effects = tree.reduce(event);
            assert!(
                !effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::Stop { .. })
                        || matches!(effect,Effect::Launch {node} if *node == child))
            );
            assert!(
                effects
                    .iter()
                    .any(|effect| matches!(effect,Effect::Launch {node} if *node == root))
            );
            assert!(approve(&mut tree, child, "held").is_empty());
            let result = &tree.node(root).unwrap().task_pending()[1];
            assert!(
                matches!(result.content.as_slice(), [Content::ToolCallRes {call_id,content:Value::String(value)}] if call_id == "held" && value == reason)
            );
        }
    }

    #[test]
    fn inconsistent_call_ids_fail_the_job_before_creating_any_children() {
        for (requests, decisions) in [
            (vec!["one", "two"], vec!["one"]),
            (vec!["one"], vec!["one", "two"]),
            (vec!["one", "two"], vec!["one", "one"]),
            (vec!["one", "one"], vec!["one", "one"]),
            (vec![], vec!["extra"]),
            (vec!["wrong"], vec!["other"]),
        ] {
            let mut tree = Tree::new();
            enqueue(&mut tree, None, text("work"));
            let root = tree.root().unwrap();
            let result = Message::new(
                Role::Assistant,
                requests
                    .into_iter()
                    .flat_map(|id| call(id).content)
                    .collect(),
            );
            let effects = complete(
                &mut tree,
                root,
                result,
                decisions
                    .into_iter()
                    .map(|id| CallDecision::Allow(planned(id)))
                    .collect(),
            );
            assert!(!effects.iter().any(|effect| matches!(
                effect,
                Effect::Launch { .. } | Effect::Publish(TreeEvent::NodeCreated { .. })
            )));
            assert!(tree.node(root).unwrap().children().is_empty());
            assert_eq!(tree.node(root).unwrap().phase(), Phase::Failed);
        }
    }

    #[test]
    fn mixed_plan_waits_for_both_the_running_and_held_children() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("work"));
        let root = tree.root().unwrap();
        let request = Message::new(
            Role::Assistant,
            ["run", "invalid", "hold"]
                .into_iter()
                .flat_map(|id| call(id).content)
                .collect(),
        );
        complete(
            &mut tree,
            root,
            request.clone(),
            vec![
                CallDecision::Allow(planned("run")),
                CallDecision::Deny {
                    call_id: "invalid".into(),
                    reason: "missing params".into(),
                },
                CallDecision::Suspend(planned("hold")),
            ],
        );
        let children = tree.node(root).unwrap().children().to_vec();
        assert_eq!(children.len(), 2);
        assert!(tree.node(children[0]).unwrap().job().is_some());
        assert!(tree.node(children[1]).unwrap().job().is_none());
        assert_eq!(tree.node(root).unwrap().task_pending()[0], request);
        finish(
            &mut tree,
            children[0],
            Message::new(Role::Tool, vec![Content::new_tool_result("run", json!(42))]),
        );
        assert_eq!(tree.node(root).unwrap().phase(), Phase::Awaiting);
        deny(&mut tree, children[1], "hold", "cancelled");
        let parent = tree.node(root).unwrap();
        assert_eq!(parent.phase(), Phase::Running);
        assert_eq!(parent.task_pending().len(), 4);
        for (result, (id, value)) in parent.task_pending()[1..].iter().zip([
            ("invalid", json!("missing params")),
            ("run", json!(42)),
            ("hold", json!("cancelled")),
        ]) {
            assert!(
                matches!(result.content.as_slice(), [Content::ToolCallRes {call_id,content}] if call_id == id && content == &value)
            );
        }
    }

    #[test]
    fn a_capability_child_awaits_approval_with_its_own_contents() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("work"));
        let root = tree.root().unwrap();
        let input = vec![Content::new_text("describe"), Content::new_image("YWJj")];
        let effects = complete(
            &mut tree,
            root,
            call("ocr"),
            vec![CallDecision::Suspend(PlannedCall {
                call_name: "deepseek-ocr".into(),
                input: input.clone(),
                ..planned("ocr")
            })],
        );
        let child = tree.node(root).unwrap().children()[0];
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Publish(TreeEvent::ApprovalRequested { node, task_id, route, args })
                    if *node == child && task_id == "ocr" && route == "deepseek-ocr" && *args == json!(input)
            ))
        );
        assert_eq!(
            tree.node(child).unwrap().task_pending(),
            vec![Message::new(Role::User, input.clone())]
        );
        let effects = approve(&mut tree, child, "ocr");
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Launch { node } if *node == child))
        );
        assert_eq!(
            tree.node(child).unwrap().task_pending(),
            vec![Message::new(Role::User, input)]
        );
    }

    #[test]
    fn a_delivered_capability_child_keeps_running_on_its_own() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        complete(
            &mut tree,
            root,
            call("ask"),
            vec![CallDecision::Allow(PlannedCall {
                call_name: "deepseek-chat".into(),
                input: text("sub task").content,
                ..planned("ask")
            })],
        );
        let child = tree.node(root).unwrap().children()[0];
        finish(&mut tree, child, answer("first"));
        assert!(tree.node(child).unwrap().delivered());
        assert_eq!(tree.node(root).unwrap().task_pending().len(), 2);
        enqueue(&mut tree, Some(child), text("again"));
        assert_eq!(tree.node(child).unwrap().phase(), Phase::Running);
        finish(&mut tree, child, answer("second"));
        assert!(tree.node(child).unwrap().result().is_none());
        assert_eq!(tree.node(child).unwrap().phase(), Phase::Done);
        assert_eq!(tree.node(root).unwrap().task_pending().len(), 2);
    }

    #[test]
    fn a_background_child_awaits_approval_and_delivers_its_result_later() {
        for approved in [true, false] {
            let mut tree = Tree::new();
            enqueue(&mut tree, None, text("question"));
            let root = tree.root().unwrap();
            let effects = complete(
                &mut tree,
                root,
                call("bg"),
                vec![CallDecision::Suspend(PlannedCall {
                    call_name: "deepseek-chat".into(),
                    input: text("sub task").content,
                    mode: Mode::Background,
                    ..planned("bg")
                })],
            );
            let child = tree.node(root).unwrap().children()[0];
            assert!(tree.node(child).unwrap().detached());
            assert_eq!(tree.node(child).unwrap().phase(), Phase::Suspended);
            assert!(effects.iter().any(|effect| matches!(
                effect,
                Effect::Publish(TreeEvent::ApprovalRequested { node, .. }) if *node == child
            )));
            assert!(
                matches!(tree.node(root).unwrap().task_pending()[1].content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "bg")
            );
            assert!(
                effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::Launch { node } if *node == root))
            );

            if approved {
                let effects = approve(&mut tree, child, "bg");
                assert!(
                    effects
                        .iter()
                        .any(|effect| matches!(effect, Effect::Launch { node } if *node == child))
                );
                assert_eq!(tree.node(child).unwrap().phase(), Phase::Running);
                assert!(tree.node(root).unwrap().pending().is_empty());
            } else {
                deny(&mut tree, child, "bg", "not allowed");
                assert!(tree.node(child).unwrap().delivered());
                let pending = tree.node(root).unwrap().pending().to_vec();
                let [denial] = pending.as_slice() else {
                    panic!("expected one denial message: {pending:?}");
                };
                assert_eq!(denial.role, Role::User);
                assert!(
                    matches!(denial.content.as_slice(), [Content::Text { content }] if content.contains("not allowed"))
                );
                assert_eq!(tree.node(root).unwrap().task_pending().len(), 2);
            }
        }
    }

    #[test]
    fn input_moves_to_task_pending_and_later_input_waits() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("first"));
        let root = tree.root().unwrap();
        assert!(tree.node(root).unwrap().contexts().is_empty());
        assert!(tree.node(root).unwrap().pending().is_empty());
        assert_eq!(tree.node(root).unwrap().task_pending(), vec![text("first")]);
        enqueue(&mut tree, Some(root), text("later"));
        assert_eq!(tree.node(root).unwrap().pending(), vec![text("later")]);
        finish(&mut tree, root, answer("first answer"));
        let node = tree.node(root).unwrap();
        assert_eq!(node.contexts(), vec![text("first"), answer("first answer")]);
        assert_eq!(node.task_pending(), vec![text("later")]);
        assert!(node.result().is_none());
        assert!(node.delivered());
        finish(&mut tree, root, answer("second answer"));
        assert_eq!(tree.node(root).unwrap().phase(), Phase::Done);
        assert!(tree.node(root).unwrap().task_pending().is_empty());
    }

    #[test]
    fn tool_chain_excludes_pending_and_delivered_children_do_not_block() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        complete(
            &mut tree,
            root,
            call("first"),
            vec![CallDecision::Allow(PlannedCall {
                input: text("child work").content,
                call_name: "chat".into(),
                ..planned("first")
            })],
        );
        let child = tree.node(root).unwrap().children()[0];
        assert_eq!(tree.node(root).unwrap().contexts(), vec![text("question")]);
        assert_eq!(tree.node(root).unwrap().task_pending(), vec![call("first")]);
        enqueue(&mut tree, Some(root), text("later"));
        enqueue(&mut tree, Some(child), text("child later"));
        let response = Message::new(
            Role::Tool,
            vec![Content::new_tool_result("first", json!(42))],
        );
        finish(&mut tree, child, response.clone());
        assert!(tree.node(child).unwrap().delivered());
        assert!(tree.node(child).unwrap().result().is_none());
        assert_eq!(tree.node(child).unwrap().phase(), Phase::Running);
        assert_eq!(tree.node(root).unwrap().phase(), Phase::Running);
        assert_eq!(
            tree.node(root).unwrap().task_pending(),
            vec![call("first"), response]
        );
        assert_eq!(tree.node(root).unwrap().pending(), vec![text("later")]);
        complete(
            &mut tree,
            root,
            call("second"),
            vec![CallDecision::Allow(planned("second"))],
        );
        let second = tree.node(root).unwrap().children()[1];
        finish(
            &mut tree,
            second,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("second", json!(43))],
            ),
        );
        assert_eq!(tree.node(root).unwrap().phase(), Phase::Running);
        finish(&mut tree, child, answer("private"));
        assert!(tree.node(child).unwrap().result().is_none());
        assert_eq!(tree.node(root).unwrap().pending(), vec![text("later")]);
        finish(&mut tree, root, answer("final"));
        assert_eq!(tree.node(root).unwrap().task_pending(), vec![text("later")]);
    }

    #[test]
    fn a_reasoning_part_does_not_hide_the_tool_calls() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let mut mixed = call("first");
        mixed.content.insert(
            0,
            Content::Reasoning {
                content: "think".to_string(),
                signature: None,
            },
        );
        complete(
            &mut tree,
            root,
            mixed,
            vec![CallDecision::Allow(planned("first"))],
        );
        let node = tree.node(root).unwrap();
        assert_eq!(node.phase(), Phase::Awaiting);
        assert_eq!(node.children().len(), 1);
    }

    #[test]
    fn unclaimed_result_blocks_new_work_until_parent_takes_it() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Running, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent)
            .unwrap()
            .push_task_pending(call("call"));
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("call".into()),
                Some("ocr".into()),
                None,
                false,
                false,
            )
            .unwrap();
        enqueue(&mut tree, Some(child), text("work"));
        enqueue(&mut tree, Some(child), text("later"));
        finish(&mut tree, child, answer("value"));
        let node = tree.node(child).unwrap();
        assert_eq!(node.phase(), Phase::Done);
        assert!(!node.delivered());
        assert_eq!(node.pending(), vec![text("later")]);
        assert!(
            matches!(node.result().unwrap().content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "call")
        );
        enqueue(&mut tree, Some(child), text("more"));
        assert_eq!(tree.node(child).unwrap().phase(), Phase::Done);
        tree.node_mut(parent).unwrap().set_phase(Phase::Awaiting);
        tree.reduce(Event::Recovered { node: parent });
        assert!(tree.node(child).unwrap().delivered());
        assert_eq!(tree.node(child).unwrap().phase(), Phase::Running);
        assert!(tree.node(child).unwrap().result().is_none());
        finish(&mut tree, child, answer("private"));
        assert!(tree.node(child).unwrap().result().is_none());
        assert_eq!(
            tree.node(child).unwrap().contexts().last(),
            Some(&answer("private"))
        );
    }

    #[test]
    fn background_result_enters_pending_once_without_touching_active_job() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let mut request = call("background");
        if let Content::ToolCallReq { call_arguments, .. } = &mut request.content[0] {
            *call_arguments = Some("{\"mode\":\"background\",\"params\":42}".into());
        }
        complete(
            &mut tree,
            root,
            request,
            vec![CallDecision::Allow(PlannedCall {
                mode: Mode::Background,
                ..planned("background")
            })],
        );
        let child = tree.node(root).unwrap().children()[0];
        assert_eq!(tree.node(root).unwrap().phase(), Phase::Running);
        let active = tree.node(root).unwrap().task_pending().to_vec();
        assert!(
            matches!(active[0].content.as_slice(), [Content::ToolCallReq { call_id, .. }] if call_id == "background")
        );
        assert!(
            matches!(active[1].content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "background")
        );
        enqueue(&mut tree, Some(child), text("more"));
        finish(
            &mut tree,
            child,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("background", json!(42))],
            ),
        );
        assert_eq!(tree.node(root).unwrap().task_pending(), active);
        assert_eq!(tree.node(root).unwrap().pending().len(), 1);
        assert_eq!(tree.node(root).unwrap().pending()[0].role, Role::User);
        assert!(matches!(
            tree.node(root).unwrap().pending()[0].content.as_slice(),
            [Content::Text { .. }]
        ));
        assert!(tree.node(child).unwrap().delivered());
        assert_eq!(tree.node(child).unwrap().phase(), Phase::Running);
        assert_eq!(tree.node(child).unwrap().task_pending(), vec![text("more")]);
        assert!(tree.node(child).unwrap().pending().is_empty());
        assert_eq!(tree.node(root).unwrap().pending().len(), 1);
    }

    #[test]
    fn recovered_running_task_uses_same_input_and_ignores_old_events() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("work"));
        let root = tree.root().unwrap();
        let old_job = tree.node(root).unwrap().job().unwrap();
        enqueue(&mut tree, Some(root), text("later"));
        let mut restored = Tree::new();
        restored.restore(tree.nodes.into_values().collect());
        restored.reduce(Event::Recovered { node: root });
        let node = restored.node(root).unwrap();
        assert_eq!(node.task_pending(), vec![text("work")]);
        assert_eq!(node.pending(), vec![text("later")]);
        assert!(node.contexts().is_empty());
        assert!(node.job().unwrap() > old_job);
        assert!(restored.reduce(Event::Recovered { node: root }).is_empty());
        assert!(
            restored
                .reduce(Event::Completed {
                    node: root,
                    job: old_job,
                    result: answer("stale"),
                    plan: ToolPlan::default(),
                })
                .is_empty()
        );
        finish(&mut restored, root, answer("done"));
        assert_eq!(
            restored.node(root).unwrap().task_pending(),
            vec![text("later")]
        );
    }

    #[test]
    fn recovery_reuses_tool_input_and_does_not_spawn_existing_children_again() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent)
            .unwrap()
            .push_task_pending(call("retry"));
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("retry".into()),
                Some("tool".into()),
                Some(planned("retry").input),
                false,
                false,
            )
            .unwrap();
        tree.start_round(child);
        let original = tree.node(child).unwrap().task_pending().to_vec();
        let mut restored = Tree::new();
        restored.restore(tree.nodes.into_values().collect());

        restored.reduce(Event::Recovered { node: parent });
        restored.reduce(Event::Recovered { node: child });

        assert_eq!(restored.nodes().count(), 2);
        assert_eq!(restored.node(parent).unwrap().phase(), Phase::Awaiting);
        assert_eq!(restored.node(child).unwrap().task_pending(), original);
        assert!(
            matches!(original[0].content.as_slice(), [Content::ToolCallReq { call_id, call_arguments: Some(arguments), .. }] if call_id == "retry" && arguments == r#"{"params":"a.txt"}"#)
        );
        finish(
            &mut restored,
            child,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("retry", json!(42))],
            ),
        );
        assert!(restored.node(child).unwrap().delivered());
        assert!(restored.node(child).unwrap().task_pending().is_empty());
        assert_eq!(restored.node(parent).unwrap().phase(), Phase::Running);
        assert_eq!(restored.node(parent).unwrap().task_pending().len(), 2);
    }

    #[test]
    fn recovery_delivers_saved_result_before_restarting_child() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent)
            .unwrap()
            .push_task_pending(call("saved"));
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("saved".into()),
                None,
                Some(vec![Content::new_text("later")]),
                false,
                false,
            )
            .unwrap();
        tree.node_mut(child).unwrap().set_result(Message::new(
            Role::Tool,
            vec![Content::new_tool_result("saved", json!(42))],
        ));
        let mut restored = Tree::new();
        restored.restore(tree.nodes.into_values().collect());
        let parent_effects = restored.reduce(Event::Recovered { node: parent });
        let child_effects = restored.reduce(Event::Recovered { node: child });
        assert_eq!(
            parent_effects
                .iter()
                .filter(|effect| matches!(effect, Effect::Launch { .. }))
                .count(),
            2
        );
        assert!(child_effects.is_empty());
        assert!(restored.node(child).unwrap().delivered());
        assert!(restored.node(child).unwrap().result().is_none());
        assert_eq!(restored.node(parent).unwrap().task_pending().len(), 2);
    }

    #[test]
    fn recovery_missing_active_input_fails_without_using_queued_work_as_retry() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Running, None, None, None, false, false)
            .unwrap();
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Running,
                Some("lost".into()),
                None,
                Some(vec![Content::new_text("later")]),
                false,
                false,
            )
            .unwrap();
        tree.reduce(Event::Recovered { node: child });
        let child = tree.node(child).unwrap();
        assert_eq!(child.phase(), Phase::Failed);
        assert!(child.result().is_some());
        assert!(!child.delivered());
        assert_eq!(child.pending(), vec![text("later")]);
        assert!(child.task_pending().is_empty());
    }

    #[test]
    fn denied_decision_produces_a_response_in_current_task() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let mut request = call("bad");
        if let Content::ToolCallReq { call_arguments, .. } = &mut request.content[0] {
            *call_arguments = None;
        }
        complete(
            &mut tree,
            root,
            request.clone(),
            vec![CallDecision::Deny {
                call_id: "bad".into(),
                reason: "invalid parameters".into(),
            }],
        );
        let root = tree.node(root).unwrap();
        assert_eq!(root.phase(), Phase::Running);
        assert_eq!(root.task_pending()[0], request);
        assert!(
            matches!(root.task_pending()[1].content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "bad")
        );
        assert!(root.pending().is_empty());
    }

    #[test]
    fn abort_commits_active_input_and_never_republishes_a_delivered_result() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Done, None, None, None, false, false)
            .unwrap();
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("once".into()),
                None,
                None,
                false,
                false,
            )
            .unwrap();
        tree.node_mut(child).unwrap().set_delivered(true);
        enqueue(&mut tree, Some(child), text("active"));
        enqueue(&mut tree, Some(child), text("later"));
        tree.reduce(Event::Abort { node: child });
        let node = tree.node(child).unwrap();
        assert_eq!(node.phase(), Phase::Aborted);
        assert_eq!(node.contexts()[0], text("active"));
        assert_eq!(node.contexts().len(), 2);
        assert_eq!(node.pending(), vec![text("later")]);
        assert!(node.task_pending().is_empty());
        assert!(node.result().is_none());
        assert!(node.delivered());
        assert!(tree.node(parent).unwrap().pending().is_empty());
    }

    #[test]
    fn delivered_child_finishing_again_does_not_resume_its_parent() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Aborted, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent)
            .unwrap()
            .push_pending(text("waiting for explicit resume"));
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("already delivered".into()),
                None,
                None,
                false,
                false,
            )
            .unwrap();
        tree.node_mut(child).unwrap().set_delivered(true);
        enqueue(&mut tree, Some(child), text("independent work"));

        let effects = finish(&mut tree, child, answer("private"));

        assert_eq!(tree.node(parent).unwrap().phase(), Phase::Aborted);
        assert_eq!(
            tree.node(parent).unwrap().pending(),
            vec![text("waiting for explicit resume")]
        );
        assert!(tree.node(child).unwrap().result().is_none());
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Launch { node } if *node == parent))
        );
    }

    #[test]
    fn abort_stops_job_and_keeps_unrelated_pending() {
        let mut tree = Tree::new();
        let root = tree
            .insert_node(None, Phase::Running, None, None, None, false, false)
            .unwrap();
        let input = Message::new(Role::User, vec![Content::new_text("next request")]);
        let notice = Message::new(Role::Assistant, vec![Content::new_text("notice")]);
        let current = tree.node_mut(root).unwrap();
        current.set_job(Some(1));
        let job = current.job().unwrap();
        current.push_pending(input.clone());
        current.push_pending(notice.clone());
        current.set_error(Some("previous failure".to_string()));

        let effects = tree.abort_node(root);

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Aborted, error: None }),
            Effect::Stop { node, job: stopped },
        ] if *node == root && *changed == root && *stopped == job));
        let current = tree.node(root).unwrap();
        assert_eq!(current.phase(), Phase::Aborted);
        assert_eq!(current.job(), None);
        assert_eq!(current.error(), None);
        assert_eq!(current.pending(), vec![input, notice]);
        assert!(current.result().is_none());
        assert_eq!(current.contexts().len(), 1);
        assert_eq!(current.contexts()[0].role, Role::Assistant);
        assert!(
            matches!(current.contexts()[0].content.as_slice(), [Content::Text { content }] if !content.is_empty())
        );
        assert!(tree.abort_node(root).is_empty());
        assert_eq!(tree.node(root).unwrap().contexts().len(), 1);
    }

    #[test]
    fn abort_result_uses_route_and_task_id() {
        for (route, task_id, role) in [
            (None, Some("task"), Role::Tool),
            (Some("ocr"), Some("task"), Role::Tool),
            (Some("tool"), Some("task"), Role::Tool),
            (Some("tool"), None, Role::Assistant),
        ] {
            let mut tree = Tree::new();
            let root = tree
                .insert_node(None, Phase::Awaiting, None, None, None, false, false)
                .unwrap();
            let child = tree
                .insert_node(
                    Some(root),
                    Phase::Running,
                    task_id.map(str::to_string),
                    route.map(str::to_string),
                    None,
                    false,
                    false,
                )
                .unwrap();
            if route == Some("tool") {
                tree.node_mut(child)
                    .unwrap()
                    .push_task_pending(Message::new(Role::User, planned("task").input));
            }

            let effects = tree.abort_node(child);

            assert_eq!(effects.len(), 1);
            let current = tree.node(child).unwrap();
            let result = current.result().unwrap();
            assert_eq!(result.role, role);
            assert_eq!(
                current.contexts().last().unwrap().role,
                if route == Some("tool") && task_id.is_some() {
                    Role::Tool
                } else {
                    Role::Assistant
                }
            );
            if role == Role::Tool {
                assert!(
                    matches!(result.content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "task")
                );
            }
        }
    }

    #[test]
    fn abort_closes_pending_calls_without_replacing_existing_results() {
        let mut tree = Tree::new();
        let root = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false, false)
            .unwrap();
        let calls = Message::new(
            Role::Assistant,
            ["done", "waiting"]
                .into_iter()
                .map(|id| Content::ToolCallReq {
                    call_id: id.to_string(),
                    call_name: "tool".to_string(),
                    call_arguments: None,
                })
                .collect(),
        );
        let done = Message::new(
            Role::Tool,
            vec![Content::new_tool_result("done", json!(42))],
        );
        let input = Message::new(Role::User, vec![Content::new_text("next")]);
        let node = tree.node_mut(root).unwrap();
        node.push_pending(input.clone());
        node.push_task_pending(calls.clone());
        node.push_task_pending(done.clone());

        tree.abort_node(root);

        let current = tree.node(root).unwrap();
        assert_eq!(current.pending(), vec![input]);
        assert_eq!(current.contexts().len(), 4);
        assert_eq!(current.contexts()[0], calls);
        assert_eq!(current.contexts()[1], done);
        assert!(
            matches!(current.contexts()[2].content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "waiting")
        );
        assert_eq!(current.contexts()[3].role, Role::Assistant);
        assert!(current.result().is_none());
    }

    #[test]
    fn abort_subtree_collects_child_results_and_stops_background_jobs() {
        let mut tree = Tree::new();
        let root = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false, false)
            .unwrap();
        let child = tree
            .insert_node(
                Some(root),
                Phase::Done,
                Some("done".to_string()),
                None,
                None,
                false,
                false,
            )
            .unwrap();
        let done = Message::new(
            Role::Tool,
            vec![Content::new_tool_result("done", json!(42))],
        );
        tree.node_mut(child).unwrap().set_result(done.clone());
        let background = tree
            .insert_node(
                Some(root),
                Phase::Running,
                Some("background".to_string()),
                Some("tool".to_string()),
                None,
                false,
                true,
            )
            .unwrap();
        tree.push_pending_call_res(
            root,
            "background",
            background_marker(root, "background", "is running"),
        );
        tree.node_mut(root).unwrap().set_job(Some(1));
        tree.node_mut(background).unwrap().set_job(Some(2));

        let effects = tree.reduce(Event::Abort { node: root });

        assert_eq!(tree.node(child).unwrap().phase(), Phase::Done);
        assert!(tree.node(child).unwrap().result().is_none());
        assert_eq!(tree.node(background).unwrap().phase(), Phase::Aborted);
        assert!(tree.node(root).unwrap().contexts().contains(&done));
        let stops: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Stop { node, .. } => Some(*node),
                _ => None,
            })
            .collect();
        assert_eq!(stops, vec![background, root]);
        let current = tree.node(root).unwrap();
        assert_eq!(current.pending().len(), 1);
        assert_eq!(current.pending()[0].role, Role::User);
        assert_eq!(current.contexts().iter().flat_map(|message| &message.content).filter(|content| {
            matches!(content, Content::ToolCallRes { call_id, .. } if call_id == "background")
        }).count(), 1);
    }

    #[test]
    fn abort_ignores_missing_and_terminal_nodes() {
        let mut tree = Tree::new();
        assert!(tree.abort_node(99).is_empty());
        for phase in [Phase::Done, Phase::Failed, Phase::Aborted] {
            let node = tree
                .insert_node(None, phase, None, None, None, false, false)
                .unwrap();
            let result = Message::new(Role::Assistant, vec![Content::new_text("finished")]);
            tree.node_mut(node).unwrap().set_result(result.clone());
            assert!(tree.abort_node(node).is_empty());
            let current = tree.node(node).unwrap();
            assert_eq!(current.phase(), phase);
            assert_eq!(current.result(), Some(&result));
            assert!(current.contexts().is_empty());
        }
    }

    #[test]
    fn root_finish_publishes_phase_change_then_seal() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let output = answer("final");

        let effects = finish(&mut tree, root, output.clone());

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Done, error: None }),
            Effect::Publish(TreeEvent::Sealed { root: sealed }),
        ] if *changed == root && *sealed == root));
        let node = tree.node(root).unwrap();
        assert_eq!(node.output(), Some(&output));
        assert!(node.result().is_none());
    }

    #[test]
    fn queued_input_does_not_keep_a_terminal_tree_awake() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("first"));
        let root = tree.root().unwrap();
        enqueue(&mut tree, Some(root), text("queued"));

        let effects = tree.reduce(Event::Abort { node: root });

        assert!(
            matches!(effects.last(), Some(Effect::Publish(TreeEvent::Sealed { root: sealed })) if *sealed == root)
        );
        assert_eq!(tree.node(root).unwrap().pending(), vec![text("queued")]);
        assert!(tree.is_quiescent());
    }

    #[test]
    fn child_finish_keeps_the_raw_output_before_tool_result_wrapping() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Running, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent)
            .unwrap()
            .push_task_pending(call("call"));
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("call".into()),
                None,
                None,
                false,
                false,
            )
            .unwrap();
        enqueue(&mut tree, Some(child), text("work"));
        let output = answer("value");

        let effects = finish(&mut tree, child, output.clone());

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Done, error: None }),
        ] if *changed == child));
        let node = tree.node(child).unwrap();
        assert_eq!(node.output(), Some(&output));
        assert!(
            matches!(node.result().unwrap().content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "call")
        );
    }

    #[test]
    fn failed_completion_keeps_the_error_output() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let job = tree.node(root).unwrap().job().unwrap();

        let effects = tree.reduce(Event::Failed {
            node: root,
            job: Some(job),
            error: "boom".into(),
        });

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Failed, error: Some(error) }),
            Effect::Publish(TreeEvent::Sealed { root: sealed }),
        ] if *changed == root && *sealed == root && error.as_str() == "boom"));
        let node = tree.node(root).unwrap();
        assert_eq!(node.output(), Some(&answer("boom")));
        assert_eq!(node.error().as_deref(), Some("boom"));
    }
}
