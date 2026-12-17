use super::event::{Effect, Event};
use super::{Node, NodeId, Pending, Phase, Plan, Spawn, SpawnTarget, Step, Tree};
use crate::context::{Kind, StopReason, checked_call_ids};
use crate::handler::PreparedPrompt;
use ai::{Content, Message, Role};
use serde_json::{Map, Value, json};

impl Tree {
    pub fn reduce(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Shutdown => {
                let mut effects = Vec::new();
                for id in self.all_node_ids().into_iter().rev() {
                    effects.extend(self.abort_node(id));
                }
                effects
            }
            Event::Enqueue {
                node,
                input,
                config,
            } => {
                if !input.role.is_user() || input.content.is_empty() {
                    return vec![];
                }
                let Some(node) = self.target_or_root(node) else {
                    return vec![];
                };
                if self.rejects_input(node) {
                    log::warn!("[tree] enqueue to node {node} ignored");
                    return vec![];
                }
                if let Some(current) = self.node_mut(node) {
                    current.push_pending(Pending::Task(input, config));
                }
                self.resume(node)
            }

            Event::AppendPrompt { node, prompt } => {
                let Some(node) = self.target_or_root(node) else {
                    return vec![];
                };
                if self.rejects_input(node) {
                    log::warn!("[tree] prompt to node {node} ignored");
                    return vec![];
                }
                if matches!(prompt.role, Role::System | Role::User)
                    && let Some(current) = self.node_mut(node)
                {
                    current.push_pending(Pending::Prompt(prompt));
                }
                vec![]
            }

            Event::Approve { node, call_id } => {
                if !self.accepts_approval(node, &call_id) {
                    return vec![];
                }
                self.start_round(node)
            }

            Event::Deny {
                node,
                call_id,
                reason,
            } => {
                if !self.accepts_approval(node, &call_id) {
                    return vec![];
                }
                self.fail_node(node, reason, StopReason::Denied)
            }

            Event::Abort { node } => {
                let Some(phase) = self.node(node).map(Node::phase) else {
                    return vec![];
                };
                if phase.is_terminal() {
                    return vec![];
                }
                let mut effects = Vec::new();
                for id in self.subtree_post_order(node) {
                    effects.extend(self.abort_node(id));
                }
                effects.extend(self.deliver(node));
                effects.extend(self.reenter_parent_if_ready(node));
                effects
            }

            Event::Completed {
                node,
                job,
                mut result,
                plan,
            } => {
                if !self.accepts_job(node, job) {
                    return vec![];
                }
                let Kind::Message {
                    data, stop_reason, ..
                } = &mut result
                else {
                    return self.fail_node(node, "expected a message".into(), StopReason::Failed);
                };
                data.role = Role::Assistant;
                let Some(plan) = plan.filter(|plan| !plan.steps.is_empty()) else {
                    return self.finish_node(node, result);
                };
                *stop_reason = StopReason::ToolCalls;
                if let Err(error) = check_plan(data, &plan) {
                    return self.fail_node(node, error.into(), StopReason::Failed);
                }
                self.dispatch_plan(node, result, plan)
            }

            Event::Failed { node, job, error } => {
                if job.is_some_and(|job| !self.accepts_job(node, job)) {
                    return vec![];
                }
                let Some(current) = self.node(node) else {
                    return vec![];
                };
                if !current.phase().is_running() {
                    return vec![];
                }
                self.fail_node(node, error, StopReason::Failed)
            }

            Event::ToolDelta {
                node,
                job,
                call_id,
                delta,
            } => {
                if self.accepts_job(node, job) {
                    self.publish(node, Kind::ToolDelta { call_id, delta });
                }
                vec![]
            }
            Event::Delta { node, job, delta } => {
                if self.accepts_job(node, job) && !delta.is_empty() {
                    self.publish(node, Kind::Delta { delta });
                }
                vec![]
            }
        }
    }

    fn target_or_root(&mut self, node: Option<NodeId>) -> Option<NodeId> {
        if let Some(node) = node.filter(|id| self.node(*id).is_some()) {
            return Some(node);
        }
        if let Some(root) = self.root() {
            return Some(root);
        }
        self.insert_node(None, None)
    }

    fn rejects_input(&self, node: NodeId) -> bool {
        self.node(node).is_some_and(|node| {
            node.phase().is_suspended() || node.spawn().is_some_and(Spawn::is_call)
        })
    }

    fn accepts_job(&self, node: NodeId, job: super::JobId) -> bool {
        self.node(node)
            .is_some_and(|node| node.phase().is_running() && node.job() == Some(job))
    }

    fn accepts_approval(&self, node: NodeId, call_id: &str) -> bool {
        self.node(node).is_some_and(|node| {
            node.phase().is_suspended() && node.spawn().and_then(Spawn::call_id) == Some(call_id)
        })
    }

    fn dispatch_plan(&mut self, node: NodeId, result: Kind, plan: Plan) -> Vec<Effect> {
        let mut effects = self.emit(node, result);
        self.set_phase(node, Phase::Awaiting);
        for step in plan.steps {
            match step {
                Step::Deny { call_id, reason } => {
                    effects.extend(self.emit(
                        node,
                        Kind::Fault {
                            error: reason.clone(),
                        },
                    ));
                    let message = Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(call_id, Value::String(reason))],
                    );
                    effects
                        .extend(self.emit(node, Kind::message_with(message, StopReason::Denied)));
                }
                Step::Spawn(spawn) => effects.extend(self.spawn(node, spawn)),
            }
        }
        effects.extend(self.resume(node));
        effects
    }

    fn fail_node(&mut self, node: NodeId, error: String, reason: StopReason) -> Vec<Effect> {
        let error = if error.trim().is_empty() {
            "the task failed".into()
        } else {
            error
        };
        self.discard_unapproved_fork(node);
        let mut effects = self.ensure_spawn(node);
        effects.extend(self.emit(
            node,
            Kind::Fault {
                error: error.clone(),
            },
        ));
        let output = Message::new(Role::Assistant, vec![Content::new_text(error)]);
        effects.extend(self.finish_node(node, Kind::message_with(output, reason)));
        effects
    }

    fn finish_node(&mut self, node: NodeId, result: Kind) -> Vec<Effect> {
        let mut effects = self.emit(node, result);
        self.set_phase(node, Phase::Done);
        effects.extend(self.deliver(node));
        effects.extend(self.resume(node));
        effects.extend(self.reenter_parent_if_ready(node));
        effects
    }

    fn spawn(&mut self, parent: NodeId, step: Spawn) -> Vec<Effect> {
        let background = step.is_detached();
        let approval = step.options.approval;
        let mut effects = Vec::new();
        let Some(child) = self.insert_node(Some(parent), Some(step)) else {
            return effects;
        };
        if background
            && let Some(id) = self
                .node(child)
                .and_then(Node::spawn)
                .and_then(Spawn::call_id)
        {
            let marker = background_marker(child, id, approval);
            let message = Message::new(Role::Tool, vec![Content::new_tool_result(id, marker)]);
            effects.extend(self.emit(parent, Kind::message(message)));
        }
        if approval {
            self.set_phase(child, Phase::Suspended);
            let (Some(caller), Some(current)) = (self.node(parent), self.node(child)) else {
                return effects;
            };
            match approval_request(caller, current) {
                Ok(request) => self.publish(child, request),
                Err(error) => effects.extend(self.fail_node(child, error, StopReason::Failed)),
            }
            return effects;
        }
        effects.extend(self.start_round(child));
        effects
    }

    fn resume(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        match current.phase() {
            Phase::Suspended | Phase::Running => return vec![],
            Phase::Awaiting => {
                if current
                    .children()
                    .iter()
                    .filter_map(|id| self.node(*id))
                    .any(|child| {
                        child.by_turn() == Some(current.turn_id())
                            && !child.phase().is_terminal()
                            && !child.spawn().is_some_and(Spawn::is_detached)
                    })
                {
                    return vec![];
                }
                if !current.has_tasks() {
                    return self.launch(node, None);
                }
            }
            _ if !current.has_tasks() => return vec![],
            _ => {}
        }
        self.start_round(node)
    }

    fn start_round(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node_mut(node) else {
            return vec![];
        };
        if current.phase().is_terminal() {
            current.begin_turn();
        }
        let call = current.spawn().is_some_and(Spawn::is_call);
        let mut effects = self.ensure_spawn(node);
        if call {
            effects.extend(self.launch(node, None));
        } else {
            effects.extend(self.start_model_round(node));
        }
        effects
    }

    fn start_model_round(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node_mut(node) else {
            return vec![];
        };
        let mut tasks = current
            .spawn_mut()
            .and_then(Spawn::take_model_content)
            .unwrap_or_default();
        let mut prompts = Vec::new();
        let mut config = None;
        for item in current.take_pending() {
            match item {
                Pending::Task(message, overrides) => {
                    tasks.extend(message.content);
                    if let Some(overrides) = overrides {
                        config.get_or_insert_with(Map::new).extend(overrides);
                    }
                }
                Pending::Prompt(message) => prompts.push(message),
            }
        }
        let mut effects = Vec::new();
        let mut contents = Vec::new();
        let mut updates = None;
        if !tasks.is_empty()
            && let Some(prepared) = self
                .source()
                .and_then(|source| source.prepare(self.node(node)?.contexts()))
        {
            let message = prepared.message();
            match prepared {
                PreparedPrompt::Full { sources, .. } => {
                    effects.extend(self.emit(
                        node,
                        Kind::Prompt {
                            data: message,
                            sources: Some(sources),
                        },
                    ));
                }
                PreparedPrompt::Delta { changes, .. } => {
                    updates = Some(changes);
                    prompts.insert(0, message);
                }
            }
        }
        for message in prompts {
            if let Some(prompt) = Kind::prompt(message) {
                if let Kind::PromptUpdate { data } = &prompt {
                    contents.extend_from_slice(&data.content);
                }
                effects.extend(self.emit(node, prompt));
            }
        }
        if !tasks.is_empty() {
            let prefix = contents.len();
            contents.extend(tasks);
            let mut user = Kind::message(Message::new(Role::User, contents));
            if let Kind::Message {
                updates: saved,
                prompt_parts,
                ..
            } = &mut user
            {
                *prompt_parts = (prefix > 0).then_some(prefix);
                *saved = updates;
            }
            effects.extend(self.emit(node, user));
        }
        if self.node(node).and_then(Node::last_in_turn).is_some() {
            effects.extend(self.launch(node, config));
        }
        effects
    }

    fn launch(&mut self, node: NodeId, config: Option<Map<String, Value>>) -> Vec<Effect> {
        let job = self.next_job_id();
        if let Some(current) = self.node_mut(node) {
            current.set_job(job);
        }
        self.set_phase(node, Phase::Running);
        vec![Effect::Launch { node, config }]
    }

    fn ensure_spawn(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if !matches!(current.phase(), Phase::Idle | Phase::Suspended) {
            return vec![];
        }
        let spawn = Kind::Spawn {
            parent: current.parent(),
            data: current.spawn().cloned(),
        };
        self.emit(node, spawn)
    }

    fn discard_unapproved_fork(&mut self, node: NodeId) {
        if let Some(current) = self.node_mut(node)
            && current.phase().is_suspended()
        {
            current.discard_inheritance();
        }
    }

    fn abort_node(&mut self, node: NodeId) -> Vec<Effect> {
        self.discard_unapproved_fork(node);
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.phase().is_terminal() {
            return vec![];
        }
        let job = current.job();
        let active = current.phase().is_busy();
        let results: Vec<_> = current
            .contexts()
            .unanswered(current.turn_id())
            .map(Kind::aborted_tool)
            .collect();
        let mut effects = self.ensure_spawn(node);
        for result in results {
            effects.extend(self.emit(node, result));
        }
        if active {
            let output = Message::new(Role::Assistant, vec![Content::new_text("aborted")]);
            effects.extend(self.emit(node, Kind::message_with(output, StopReason::Aborted)));
        }
        if let Some(current) = self.node_mut(node) {
            current.take_pending();
        }
        self.set_phase(node, Phase::Aborted);
        if let Some(job) = job {
            effects.push(Effect::Stop { node, job });
        }
        effects
    }

    fn reenter_parent_if_ready(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(parent) = self.node(child).and_then(Node::parent) else {
            return vec![];
        };
        self.resume(parent)
    }

    pub(super) fn publish(&self, node: NodeId, data: Kind) {
        if self.events.receiver_count() > 0
            && let Some(current) = self.node(node)
        {
            let _ = self.events.send(current.context(data));
        }
    }

    fn emit(&mut self, node: NodeId, data: Kind) -> Vec<Effect> {
        let Some(current) = self.node_mut(node) else {
            return vec![];
        };
        let context = current.context(data);
        if context.is_request_context() {
            let accepted = current.contexts_mut().push(context.clone());
            debug_assert!(accepted, "reject an invalid live message");
        }
        if self.events.receiver_count() > 0 {
            let _ = self.events.send(context.clone());
        }
        debug_assert!(context.should_record());
        vec![Effect::Record(context)]
    }

    fn deliver(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(child) else {
            return vec![];
        };
        // Only the first turn of a child belongs to its parent's call.
        let (Some(parent), Some(origin)) = (current.parent(), current.by_turn()) else {
            return vec![];
        };
        let Some(Kind::Message {
            data: output,
            stop_reason,
            ..
        }) = current.turn_output().map(|entry| &entry.data)
        else {
            return vec![];
        };
        let reason = *stop_reason;
        let Some(spawn) = current.spawn() else {
            return vec![];
        };
        if spawn.is_detached() {
            let message = output.clone().to_text_content(Role::User);
            if let Some(current) = self.node_mut(parent) {
                current.push_pending(Pending::Task(message, None));
            }
            return vec![];
        }
        if !self
            .node(parent)
            .is_some_and(|node| node.phase().is_awaiting() && node.turn_id() == origin)
        {
            log::warn!(
                "[tree] result of the child {child} dropped: the parent {parent} is not awaiting"
            );
            return vec![];
        }
        let message = if let Some(call_id) = spawn.call_id() {
            let content = match output.content.as_slice() {
                [Content::ToolCallRes { content, .. }] if spawn.is_call() => content.clone(),
                _ => Value::String(output.clone().to_text()),
            };
            Message::new(Role::Tool, vec![Content::new_tool_result(call_id, content)])
        } else {
            output.clone()
        };
        self.emit(parent, Kind::message_with(message, reason))
    }
}

fn check_plan(result: &Message, plan: &Plan) -> Result<(), &'static str> {
    let calls = checked_call_ids(result)?;
    for step in &plan.steps {
        if let Step::Spawn(spawn) = step
            && spawn.options.approval
        {
            if !calls.clone().any(|id| Some(id) == spawn.call_id()) {
                return Err("approval request is missing");
            }
            if matches!(spawn.target, SpawnTarget::ToolCall { params: None, .. }) {
                return Err("approval input is missing");
            }
        }
    }
    Ok(())
}

fn approval_request(parent: &Node, node: &Node) -> Result<Kind, String> {
    let spawn = node.spawn().ok_or("approval target is missing")?;
    let call_id = spawn.call_id().ok_or("approval call ID is missing")?;
    let (_, name) = parent
        .contexts()
        .tool_call(parent.turn_id(), call_id)
        .ok_or("tool request is missing")?;
    let args = match &spawn.target {
        SpawnTarget::ModelRun { input, .. } => {
            serde_json::to_value(input).map_err(|e| e.to_string())?
        }
        SpawnTarget::ToolCall { params, .. } => {
            params.clone().ok_or("approval input is missing")?
        }
    };
    Ok(Kind::Approve {
        call_id: call_id.to_owned(),
        tool: name.to_owned(),
        args,
        options: spawn.options,
    })
}

fn background_marker(node_id: NodeId, call_id: &str, suspended: bool) -> Value {
    json!({
        "node_id": node_id,
        "call_id": call_id,
        "background": true,
        "status": if suspended { Phase::Suspended } else { Phase::Running }
    })
}
