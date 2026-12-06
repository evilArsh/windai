use super::{
    JobId, Node, NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
    plan::{Plan, Spawn, Step},
};
use crate::context::Context;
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
                let Some(node) = self.target_or_root(node, &mut effects) else {
                    return effects;
                };
                let Some(current) = self.node_mut(node) else {
                    log::warn!("[tree] enqueue for unknown node ignored: {node}");
                    return effects;
                };
                current.push_pending(Context::message(input));
                if !current.phase().is_terminal() {
                    return effects;
                }
                effects.extend(self.resume(node));
                effects
            }

            Event::AppendPrompt { node, prompt } => {
                let mut effects = Vec::new();
                let Some(node) = self.target_or_root(node, &mut effects) else {
                    return effects;
                };
                if let Some(current) = self.node_mut(node) {
                    current.push_context(Context::prompt(prompt));
                }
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
                input,
            } => {
                if !self.accepts_job(node, job) {
                    return vec![];
                }
                if let Some(input) = input
                    && let Some(current) = self.node_mut(node)
                {
                    current.replace_task_pending(input);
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
                    if !current.has_input() {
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

    fn target_or_root(
        &mut self,
        node: Option<NodeId>,
        effects: &mut Vec<Effect>,
    ) -> Option<NodeId> {
        if let Some(node) = node.filter(|id| self.node(*id).is_some()) {
            return Some(node);
        }
        if let Some(root) = self.root() {
            return Some(root);
        }
        let root = self.insert_node(None, Phase::Done, None, None, None, false, false)?;
        effects.push(Effect::Publish(TreeEvent::NodeCreated {
            node: root,
            parent: None,
        }));
        Some(root)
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
        current.archive_task_pending();
        current.push_task_pending(Context::message(result));
        current.set_job(None);
        current.set_error(None);
        self.set_phase(node, Phase::Awaiting);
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
        current.finish_job(result, error.clone());
        self.set_phase(node, final_phase);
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
            for context in current.take_pending() {
                current.push_task_pending(context);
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
        current.push_task_pending(Context::message(Message::new(
            Role::Tool,
            vec![Content::new_tool_result(call_id, content)],
        )));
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
            let ready = contents(current.task_pending())
                .filter_map(call_id)
                .all(|id| {
                    contents(current.task_pending()).any(|content| {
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
                    && contents(parent.task_pending())
                        .filter_map(call_id)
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
                    parent.push_pending(Context::message(result.to_text_content(Role::User)));
                } else {
                    parent.push_task_pending(Context::message(result));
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
            for context in current.take_pending() {
                current.push_task_pending(context);
            }
        }
        if !current.has_input() {
            return Vec::new();
        }
        let job = self.next_job_id();
        if let Some(current) = self.node_mut(node) {
            current.set_job(Some(job));
            current.set_error(None);
        }
        self.set_phase(node, Phase::Running);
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
                    parent.push_pending(Context::message(result.to_text_content(Role::User)));
                } else {
                    parent.push_task_pending(Context::message(result));
                }
            }
        }
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        let request = current.call_params().is_some();
        if !request {
            let call_ids: Vec<String> = contents(current.task_pending())
                .filter_map(call_id)
                .map(str::to_owned)
                .collect();
            for id in call_ids {
                let answered = contents(current.task_pending()).any(|content| {
                    matches!(content, Content::ToolCallRes { call_id, .. } if call_id == &id)
                });
                if !answered {
                    current.push_task_pending(Context::message(Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(id, json!("aborted"))],
                    )));
                }
            }
        }
        let output = node_output(current, "aborted".into());
        let job = current.job();
        current.finish_job(output, None);
        self.set_phase(node, Phase::Aborted);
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

fn contents(contexts: &[Context]) -> impl Iterator<Item = &Content> {
    contexts.iter().flat_map(|context| &context.data().content)
}

fn call_id(content: &Content) -> Option<&str> {
    match content {
        Content::ToolCallReq { call_id, .. } => Some(call_id.as_str()),
        _ => None,
    }
}

fn plan_matches(result: &Message, plan: &Plan) -> bool {
    let mut ids = HashSet::new();
    result
        .content
        .iter()
        .filter_map(call_id)
        .eq(plan.steps.iter().map(Step::call_id))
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
        None => serde_json::to_value(contents(node.task_pending()).collect::<Vec<_>>())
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
    json!({ "status": format!("the task node {status} in the background. node_id: {node_id}, call_id: {call_id}") })
}
