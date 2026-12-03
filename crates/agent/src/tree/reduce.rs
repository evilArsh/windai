use super::{
    JobId, Node, NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
    plan::{Plan, Spawn, Step},
};
use ai::{Content, Message, Role};
use serde_json::{Value, json};
use std::collections::HashSet;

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

            Event::Approve { node, call_id } => {
                if !self.accepts_approval(node, &call_id) {
                    return Vec::new();
                }
                self.start_round(node)
            }
            Event::Deny {
                node,
                call_id,
                reason,
            } => {
                if self.accepts_approval(node, &call_id) {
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
                let Some(plan) = plan else {
                    return self.finish_node(node, result, Phase::Done, None);
                };
                if !plan_matches(&result, &plan) {
                    return self.fail_node(node, "tool plan does not match result call IDs".into());
                }
                if plan.steps.is_empty() {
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
                    if current.task_pending().is_empty() && current.call_params().is_none() {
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

    fn accepts_approval(&self, node: NodeId, call_id: &str) -> bool {
        self.node(node)
            .is_some_and(|node| node.phase().is_suspended() && node.call_id() == Some(call_id))
    }

    fn dispatch_plan(&mut self, node: NodeId, result: Message, plan: Plan) -> Vec<Effect> {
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
        for step in plan.steps {
            match step {
                Step::Deny { call_id, reason } => {
                    self.push_pending_call_res(node, &call_id, Value::String(reason))
                }
                Step::Spawn(spawn) => effects.extend(self.spawn(node, spawn)),
            }
        }
        effects.extend(self.resume(node));
        effects
    }

    fn fail_node(&mut self, node: NodeId, error: String) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        let output = node_output(current, error.clone());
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

    fn spawn(&mut self, parent: NodeId, step: Spawn) -> Vec<Effect> {
        let Spawn {
            call_id,
            tool,
            input,
            detached,
            fork,
            suspended,
        } = step;
        if detached {
            self.push_pending_call_res(
                parent,
                &call_id,
                background_marker(parent, &call_id, suspended),
            );
        }
        let Some(child) = self.insert_node(
            Some(parent),
            if suspended {
                Phase::Suspended
            } else {
                Phase::Running
            },
            Some(call_id),
            Some(tool),
            Some(input),
            fork,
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
                        .any(|id| current.call_id() == Some(id))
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
        if current.task_pending().is_empty() && current.call_params().is_none() {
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
        let request = current.call_params().is_some();
        if !request {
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
        let output = node_output(current, "aborted".into());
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

/// 请求节点以响应交付, 其它节点以文本交付
fn node_output(node: &Node, text: String) -> Message {
    match (node.call_params().is_some(), node.call_id()) {
        (true, Some(call_id)) => Message::new(
            Role::Tool,
            vec![Content::new_tool_result(call_id, Value::String(text))],
        ),
        _ => Message::new(Role::Assistant, vec![Content::new_text(text)]),
    }
}

fn call_ids(message: &Message) -> impl Iterator<Item = &str> {
    message.content.iter().filter_map(|content| match content {
        Content::ToolCallReq { call_id, .. } => Some(call_id.as_str()),
        _ => None,
    })
}

fn plan_matches(result: &Message, plan: &Plan) -> bool {
    let mut ids = HashSet::new();
    call_ids(result).eq(plan.steps.iter().map(Step::call_id))
        && plan.steps.iter().all(|step| ids.insert(step.call_id()))
}

fn approval_request(node: &Node) -> Result<TreeEvent, String> {
    let (Some(call_id), Some(tool)) = (node.call_id(), node.tool()) else {
        return Err("suspended node is not a tool call".into());
    };
    let args = match node.call_params() {
        Some(params) => params.clone(),
        None if node.task_pending().is_empty() => {
            return Err("approval input is missing".into());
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
        call_id: call_id.to_owned(),
        tool: tool.to_owned(),
        args,
    })
}

fn background_marker(node_id: NodeId, call_id: &str, suspended: bool) -> Value {
    let status = if suspended {
        "awaits approval"
    } else {
        "is running"
    };
    json!({ "status": format!("the task node {status} in the background. node_id: {node_id}, tool_call_id: {call_id}") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::plan::Input;

    fn user(text: &str) -> Message {
        Message::new(Role::User, vec![Content::new_text(text)])
    }

    #[test]
    fn tool_request_is_not_a_context_message() {
        let mut tree = Tree::new();
        tree.reduce(Event::Enqueue {
            node: None,
            input: user("hi"),
        });
        let root = tree.root().expect("create the root node");
        let job = tree
            .node(root)
            .and_then(Node::job)
            .expect("launch the root node");
        let result = Message::new(
            Role::Assistant,
            vec![Content::new_tool_req("c1", "fs0m0read", Some("{}"))],
        );
        let plan = Plan {
            steps: vec![Step::Spawn(Spawn {
                call_id: "c1".into(),
                tool: "fs0m0read".into(),
                input: Input::Args(json!({ "path": "a.txt" })),
                detached: false,
                fork: false,
                suspended: false,
            })],
        };

        tree.reduce(Event::Completed {
            node: root,
            job,
            result,
            plan: Some(plan),
        });

        let child = tree
            .node(root)
            .and_then(|node| node.children().first().copied())
            .expect("spawn the tool node");
        let child = tree.node(child).expect("find the tool node");
        assert_eq!(child.call_params(), Some(&json!({ "path": "a.txt" })));
        assert!(child.task_pending().is_empty());
        assert_eq!(child.phase(), Phase::Running);

        let root = tree.node(root).expect("find the root node");
        assert_eq!(root.task_pending().len(), 1);
        assert_eq!(root.task_pending()[0].role, Role::Assistant);
    }

    fn request(
        id: NodeId,
        parent: Option<NodeId>,
        phase: Phase,
        call_params: Option<Value>,
    ) -> Node {
        let mut node = Node::new(id, parent, phase);
        node.set_call_id(Some(format!("c{id}")));
        node.set_tool(Some("t0m0f".into()));
        node.set_call_params(call_params);
        node.set_delivered(parent.is_none());
        node
    }

    fn parent_of(id: NodeId) -> Node {
        let mut node = request(id, None, Phase::Awaiting, None);
        node.push_task_pending(Message::new(
            Role::Assistant,
            vec![Content::new_tool_req("c2", "t0m0f", Some("{}"))],
        ));
        node.push_child(2);
        node
    }

    fn launched(effects: &[Effect]) -> Vec<NodeId> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Launch { node } => Some(*node),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn recovered_request_relaunches() {
        let mut tree = Tree::new();
        tree.restore(vec![
            request(1, None, Phase::Done, None),
            request(2, Some(1), Phase::Running, Some(json!({ "p": 1 }))),
        ]);
        let effects = tree.reduce(Event::Recovered { node: 2 });
        assert_eq!(launched(&effects), vec![2]);
        assert!(tree.node(2).and_then(Node::job).is_some());
    }

    #[test]
    fn finished_request_does_not_relaunch() {
        let mut tree = Tree::new();
        tree.restore(vec![
            request(1, None, Phase::Done, None),
            request(2, Some(1), Phase::Done, None),
        ]);
        let effects = tree.reduce(Event::Recovered { node: 2 });
        assert!(launched(&effects).is_empty(), "{effects:?}");
    }

    #[test]
    fn suspended_request_publishes_params() {
        let mut tree = Tree::new();
        tree.restore(vec![
            request(1, None, Phase::Done, None),
            request(2, Some(1), Phase::Suspended, Some(json!({ "p": 2 }))),
        ]);
        let effects = tree.reduce(Event::Recovered { node: 2 });
        let args = effects.iter().find_map(|effect| match effect {
            Effect::Publish(TreeEvent::ApprovalRequested { args, .. }) => Some(args.clone()),
            _ => None,
        });
        assert_eq!(args, Some(json!({ "p": 2 })));
    }

    #[test]
    fn awaiting_parent_resumes_after_recovered_child() {
        let mut tree = Tree::new();
        tree.restore(vec![
            parent_of(1),
            request(2, Some(1), Phase::Running, Some(json!({ "p": 3 }))),
        ]);

        let parent = tree.reduce(Event::Recovered { node: 1 });
        assert!(launched(&parent).is_empty(), "{parent:?}");

        let child = tree.reduce(Event::Recovered { node: 2 });
        assert_eq!(launched(&child), vec![2]);
        let job = tree
            .node(2)
            .and_then(Node::job)
            .expect("launch the recovered child");

        let effects = tree.reduce(Event::Completed {
            node: 2,
            job,
            result: Message::new(
                Role::Tool,
                vec![Content::new_tool_result("c2", json!({ "ok": true }))],
            ),
            plan: None,
        });
        assert_eq!(launched(&effects), vec![1]);

        let root = tree.node(1).expect("find the root node");
        assert_eq!(root.phase(), Phase::Running);
        assert_eq!(root.task_pending().len(), 2);
        assert!(tree.node(2).expect("find the child node").delivered());
        assert!(
            tree.node(2)
                .expect("find the child node")
                .call_params()
                .is_none()
        );
    }
}
