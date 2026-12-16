use super::event::{Effect, Event};
use super::{Node, NodeId, Pending, Phase, Plan, Spawn, SpawnTarget, Step, Tree};
use crate::context::{Context, Kind, StopReason};
use crate::handler::PreparedPrompt;
use ai::{Content, Message, Role};
use serde_json::{Value, json};
use std::collections::HashMap;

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
            Event::RecordFailed {
                node,
                structural,
                error,
            } => {
                if structural && let Some(current) = self.node_mut(node) {
                    current.mark_unrestorable();
                }
                self.emit(Context::fault(node, error))
            }
            Event::Enqueue { node, input } => {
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
                    current.push_pending(Pending::Task(input));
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

            Event::Select { node, model } => {
                let Some(current) = self.node_mut(node) else {
                    return vec![];
                };
                if current.model() == Some(&model) || current.spawn().is_some_and(Spawn::is_call) {
                    return vec![];
                }
                current.set_model(model.clone());
                let mut context = Context::select(node, model);
                context.parent_id = current.anchor().map(str::to_owned);
                self.emit(context)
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
                result.role = Role::Assistant;
                let Some(plan) = plan.filter(|plan| !plan.steps.is_empty()) else {
                    return self.finish_node(node, result, StopReason::End);
                };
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

            Event::Usage { node, job, usage } => {
                if self.accepts_job(node, job)
                    && let Some(current) = self.node_mut(node)
                    && current.active_model.is_some()
                {
                    current.active_usage = Some(usage);
                }
                vec![]
            }
            Event::ToolDelta {
                node,
                job,
                call_id,
                delta,
            } => {
                if self.accepts_job(node, job) {
                    self.publish(&Context::new(node, Kind::ToolDelta { call_id, delta }));
                }
                vec![]
            }
            Event::Delta { node, job, delta } => {
                if self.accepts_job(node, job) {
                    self.publish(&Context::delta(node, delta));
                }
                vec![]
            }
        }
    }

    fn target_or_root(&mut self, node: Option<NodeId>) -> Option<NodeId> {
        if let Some(node) = node.filter(|id| self.nodes.contains_key(id)) {
            return Some(node);
        }
        if let Some(root) = self.root() {
            return Some(root);
        }
        self.insert_node(None, Phase::Idle, None)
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

    fn dispatch_plan(&mut self, node: NodeId, result: Message, plan: Plan) -> Vec<Effect> {
        let Some(mut approval_names) = match_requests(&result, &plan) else {
            return self.fail_node(
                node,
                "the result repeats a tool call ID".into(),
                StopReason::Failed,
            );
        };
        let mut effects = self.emit(Context::message(node, result));
        self.clear_job(node);
        self.set_phase(node, Phase::Awaiting);
        for step in plan.steps {
            match step {
                Step::Deny { call_id, reason } => {
                    effects.extend(self.emit(Context::fault(node, &reason)));
                    let message = Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(call_id, Value::String(reason))],
                    );
                    effects.extend(self.emit(Context::message_with(
                        node,
                        message,
                        StopReason::Denied,
                    )));
                }
                Step::Spawn(spawn) => {
                    let name = spawn.call_id().and_then(|id| approval_names.remove(id));
                    effects.extend(self.spawn(node, spawn, name));
                }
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
        self.discard_unapproved_input(node);
        let mut effects = self.ensure_spawn(node);
        effects.extend(self.emit(Context::fault(node, &error)));
        let output = Message::new(Role::Assistant, vec![Content::new_text(error)]);
        effects.extend(self.finish_node(node, output, reason));
        effects
    }

    fn finish_node(&mut self, node: NodeId, result: Message, reason: StopReason) -> Vec<Effect> {
        let context = Context::message_with(node, result, reason);
        let mut effects = self.emit(context);
        self.clear_job(node);
        self.set_phase(node, Phase::Done);
        effects.extend(self.deliver(node));
        effects.extend(self.resume(node));
        effects.extend(self.reenter_parent_if_ready(node));
        effects
    }

    fn spawn(&mut self, parent: NodeId, step: Spawn, approval_name: Option<String>) -> Vec<Effect> {
        let background = step.is_detached();
        let approval = approval_name.is_some();
        let mut effects = Vec::new();
        let Some(child) = self.insert_node(
            Some(parent),
            if approval {
                Phase::Suspended
            } else {
                Phase::Running
            },
            Some(step),
        ) else {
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
            effects.extend(self.emit(Context::message(parent, message)));
        }
        if let Some(name) = approval_name {
            self.set_phase(child, Phase::Suspended);
            let Some(current) = self.node(child) else {
                return effects;
            };
            match approval_request(current, name) {
                Ok(context) => self.publish(&context),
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
        if current.phase().is_suspended() || current.phase().is_running() {
            return vec![];
        }
        if current.phase().is_awaiting() && !self.all_children_terminal(node) {
            return vec![];
        }
        if !current.phase().is_awaiting()
            && !current
                .pending()
                .iter()
                .any(|item| matches!(item, Pending::Task(_)))
        {
            return vec![];
        }
        self.start_round(node)
    }

    fn start_round(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.job().is_some() {
            return vec![];
        }
        let continuation = current.phase().is_awaiting();
        let call = current.spawn().is_some_and(|c| c.is_call());
        let first = !current.started();
        let mut effects = self.ensure_spawn(node);
        if call {
            if first {
                effects.extend(self.launch(node));
            }
        } else {
            effects.extend(self.start_model_round(node, continuation));
        }
        effects
    }

    fn start_model_round(&mut self, node: NodeId, continuation: bool) -> Vec<Effect> {
        let mut effects = Vec::new();
        if !continuation {
            let Some(current) = self.node_mut(node) else {
                return effects;
            };
            let mut tasks = current
                .spawn_mut()
                .and_then(Spawn::take_model_content)
                .unwrap_or_default();
            let mut prompts = Vec::new();
            for item in current.take_pending() {
                match item {
                    Pending::Task(message) => tasks.extend(message.content),
                    Pending::Prompt(message) => prompts.push(message),
                }
            }
            let mut contents = Vec::new();
            let mut updates = None;
            if !tasks.is_empty()
                && let Some(prepared) = self
                    .source
                    .as_ref()
                    .and_then(|source| source.prepare(self.node(node)?.contexts()))
            {
                let message = prepared.message();
                match prepared {
                    PreparedPrompt::Full { sources, .. } => {
                        let mut prompt = Context::message(node, message);
                        if let Kind::Prompt { sources: saved, .. } = &mut prompt.data {
                            *saved = Some(sources);
                        }
                        effects.extend(self.emit(prompt));
                    }
                    PreparedPrompt::Delta { changes, .. } => {
                        updates = Some(changes);
                        prompts.insert(0, message);
                    }
                }
            }
            for message in prompts {
                if let Some(prompt) = Context::prompt(node, message) {
                    if let Kind::PromptUpdate { data } = &prompt.data {
                        contents.extend_from_slice(&data.content);
                    }
                    effects.extend(self.emit(prompt));
                }
            }
            if !tasks.is_empty() {
                let prefix = contents.len();
                contents.extend(tasks);
                let mut anchor = Context::message(node, Message::new(Role::User, contents));
                if let Kind::Message {
                    updates: saved,
                    prompt_parts,
                    ..
                } = &mut anchor.data
                {
                    *prompt_parts = (prefix > 0).then_some(prefix);
                    *saved = updates;
                }
                effects.extend(self.emit(anchor));
            }
        }
        let Some(current) = self.node(node) else {
            return effects;
        };
        if !current.contexts().entries().iter().any(Context::is_message) {
            return effects;
        }
        effects.extend(self.launch(node));
        effects
    }

    fn launch(&mut self, node: NodeId) -> Vec<Effect> {
        let job = self.next_job_id();
        if let Some(current) = self.node_mut(node) {
            current.set_job(Some(job));
        }
        self.set_phase(node, Phase::Running);
        vec![Effect::Launch { node }]
    }

    fn clear_job(&mut self, node: NodeId) {
        if let Some(current) = self.node_mut(node) {
            current.set_job(None);
            current.active_model = None;
            current.active_usage = None;
        }
    }

    fn ensure_spawn(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.started() {
            return vec![];
        }
        let mut context = Context::spawn(node, current.parent(), current.spawn().cloned());
        context.at = current.started_at_ms();
        // The parent may have started another turn while approval was pending
        context.parent_id = current.anchor().map(str::to_owned);
        let mut effects = self.emit(context);
        if let Some(current) = self.node_mut(node) {
            current.mark_started();
            if let (Some(parent), Some(upto)) = (current.parent(), current.take_fork_upto()) {
                effects.extend(self.emit(Context::fork(node, parent, upto)));
            }
        }
        effects
    }

    fn discard_unapproved_input(&mut self, node: NodeId) {
        if let Some(current) = self.node_mut(node)
            && current.phase().is_suspended()
            && !current.started()
        {
            current.discard_initial_input();
        }
    }

    fn abort_node(&mut self, node: NodeId) -> Vec<Effect> {
        self.discard_unapproved_input(node);
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.phase().is_terminal() {
            return vec![];
        }
        let job = current.job();
        let results: Vec<_> = current
            .contexts()
            .unanswered()
            .into_iter()
            .map(|(request, _, call_id)| request.interrupted_tool(node, call_id, "aborted"))
            .collect();
        let mut effects = self.ensure_spawn(node);
        for result in results {
            effects.extend(self.emit(result));
        }
        if self.ancestors(node).any(|node| node.anchor().is_some()) {
            let output = Message::new(Role::Assistant, vec![Content::new_text("aborted")]);
            effects.extend(self.emit(Context::message_with(node, output, StopReason::Aborted)));
        }
        self.clear_job(node);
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

    pub(crate) fn publish(&self, context: &Context) {
        if self.events.receiver_count() > 0 {
            let _ = self.events.send(context.clone());
        }
    }

    fn emit(&mut self, mut context: Context) -> Vec<Effect> {
        if let Kind::Message { data, .. } = &context.data
            && !matches!(data.role, Role::User | Role::System)
            && context.parent_id.is_none()
        {
            context.parent_id = self
                .ancestors(context.node)
                .find_map(Node::anchor)
                .map(str::to_owned);
        }
        if context.is_request_context()
            && let Some(node) = self.node_mut(context.node)
        {
            if let Kind::Message { data, model, .. } = &mut context.data
                && data.role.is_assistant()
            {
                *model = node.active_model.clone();
                data.meta.usage = data.meta.usage.or(node.active_usage);
            }
            node.push_context(context.clone());
        }
        self.publish(&context);
        if context.should_record()
            && (matches!(context.data, Kind::Fault { .. }) || self.restorable(context.node))
        {
            vec![Effect::Record(context)]
        } else {
            vec![]
        }
    }

    fn set_delivered(&mut self, node: NodeId) {
        if let Some(current) = self.node_mut(node) {
            current.set_delivered(true);
        }
    }

    fn deliver(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(child) else {
            return vec![];
        };
        if current.delivered() {
            return vec![];
        }
        let Some(parent) = current.parent() else {
            return vec![];
        };
        let Some((output, reason)) = current.contexts().last_message() else {
            return vec![];
        };
        let detached = current.spawn().is_some_and(Spawn::is_detached);
        let call = current.spawn().is_some_and(Spawn::is_call);
        let call_id = current
            .spawn()
            .and_then(Spawn::call_id)
            .map(|id| id.to_owned());
        let output = output.clone();
        if detached {
            let message = output.to_text_content(Role::User);
            if let Some(current) = self.node_mut(parent) {
                current.push_pending(Pending::Task(message));
            }
            self.set_delivered(child);
            return vec![];
        }
        if !self
            .node(parent)
            .is_some_and(|node| node.phase().is_awaiting())
        {
            log::warn!(
                "[tree] result of the child {child} dropped: the parent {parent} is not awaiting"
            );
            self.set_delivered(child);
            return vec![];
        }
        let message = if let Some(call_id) = call_id {
            let content =
                if call && let [Content::ToolCallRes { content, .. }] = output.content.as_slice() {
                    content.clone()
                } else {
                    Value::String(output.to_text())
                };
            Message::new(Role::Tool, vec![Content::new_tool_result(call_id, content)])
        } else {
            output
        };
        let effects = self.emit(Context::message_with(parent, message, reason));
        self.set_delivered(child);
        effects
    }
}

fn match_requests(result: &Message, plan: &Plan) -> Option<HashMap<String, String>> {
    let mut names = HashMap::new();
    for content in &result.content {
        let Content::ToolCallReq {
            call_id, call_name, ..
        } = content
        else {
            continue;
        };
        if names.insert(call_id.as_str(), call_name.as_str()).is_some() {
            return None;
        }
    }
    let mut approvals = HashMap::new();
    for step in &plan.steps {
        if matches!(step, Step::Spawn(spawn) if spawn.options.approval) {
            let id = step.call_id()?;
            approvals.insert(id.to_owned(), (*names.get(id)?).to_owned());
        }
    }
    Some(approvals)
}

fn approval_request(node: &Node, name: String) -> Result<Context, String> {
    let spawn = node.spawn().ok_or("approval target is missing")?;
    let call_id = spawn.call_id().ok_or("approval call ID is missing")?;
    let args = match &spawn.target {
        SpawnTarget::Model { input, .. } => {
            serde_json::to_value(input).map_err(|e| e.to_string())?
        }
        SpawnTarget::Tool { params, .. } => params.clone().ok_or("approval input is missing")?,
    };
    Ok(Context::approve(
        node.id(),
        call_id,
        name,
        args,
        spawn.options,
    ))
}

fn background_marker(node_id: NodeId, call_id: &str, suspended: bool) -> Value {
    json!({
        "node_id": node_id,
        "call_id": call_id,
        "background": true,
        "status": if suspended { Phase::Suspended } else { Phase::Running }
    })
}
