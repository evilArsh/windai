use super::event::{Effect, Event};
use super::{ModelRun, Node, NodeId, Phase, Plan, Spawn, Step, Tree};
use crate::context::{Context, Contexts, Kind, StopReason};
use crate::error::CoreError;
use ai::{Content, Message, Role};
use serde_json::{Value, json};
use std::collections::HashSet;

impl Tree {
    pub fn reduce(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Enqueue { node, input } => {
                let Some(node) = self.target_or_root(node) else {
                    return vec![];
                };
                if self.is_call_node(node) {
                    log::warn!("[tree] enqueue to the call node {node} ignored");
                    return vec![];
                }
                if let Some(current) = self.node_mut(node) {
                    current.push_pending(Context::message(node, input));
                }
                self.resume(node)
            }

            Event::AppendPrompt { node, prompt } => {
                let Some(node) = self.target_or_root(node) else {
                    return vec![];
                };
                if self.is_call_node(node) {
                    log::warn!("[tree] prompt to the call node {node} ignored");
                    return vec![];
                }
                let context = Context::prompt(node, prompt);
                if self.node(node).is_some_and(|node| node.logged().is_none()) {
                    if let Some(current) = self.node_mut(node) {
                        current.push_pending(context);
                    }
                    return vec![];
                }
                self.record(context).unwrap_or_default()
            }

            Event::Approve { node, call_id } => {
                if !self.accepts_approval(node, &call_id) {
                    return vec![];
                }
                self.set_phase(node, Phase::Running);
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
                self.fail_node(node, reason)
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
                let Some(plan) = plan.filter(|plan| !plan.steps.is_empty()) else {
                    return self.finish_node(node, result, Phase::Done, StopReason::End);
                };
                if !plan_matches(&result, &plan) {
                    return self.fail_node(node, "tool plan does not match result call IDs".into());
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
                self.fail_node(node, error)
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

    fn is_call_node(&self, node: NodeId) -> bool {
        self.node(node)
            .is_some_and(|node| node.spawn().is_some_and(Spawn::is_call))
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
        let context = Context::message(node, result);
        if let Some(stop) = self.record(context) {
            return stop;
        }
        self.clear_job(node);
        self.set_phase(node, Phase::Awaiting);
        let mut effects = Vec::new();
        for step in plan.steps {
            match step {
                Step::Deny { call_id, reason } => {
                    let message = Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(call_id, Value::String(reason))],
                    );
                    if let Some(stop) = self.record(Context::message(node, message)) {
                        return stop;
                    }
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
        let output = node_output(current, error);
        self.finish_node(node, output, Phase::Failed, StopReason::Error)
    }

    fn finish_node(
        &mut self,
        node: NodeId,
        result: Message,
        final_phase: Phase,
        stop_reason: StopReason,
    ) -> Vec<Effect> {
        let context = Context::message_with(node, result, stop_reason);
        if let Some(stop) = self.record(context) {
            return stop;
        }
        self.clear_job(node);
        self.set_phase(node, final_phase);
        let mut effects = self.deliver(node);
        effects.extend(self.resume(node));
        effects.extend(self.reenter_parent_if_ready(node));
        effects
    }

    fn spawn(&mut self, parent: NodeId, step: Spawn) -> Vec<Effect> {
        let background = step.is_detached();
        let approval = step.is_suspended();
        let mut effects = Vec::new();
        if background {
            let id = step.call_id().unwrap_or_default();
            let marker = background_marker(parent, id, approval);
            let message = Message::new(Role::Tool, vec![Content::new_tool_result(id, marker)]);
            if let Some(stop) = self.record(Context::message(parent, message)) {
                return stop;
            }
        }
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
        if approval {
            self.set_phase(child, Phase::Suspended);
            let Some(current) = self.node(child) else {
                return effects;
            };
            match approval_request(current) {
                Ok(context) => self.publish(&context),
                Err(error) => effects.extend(self.fail_node(child, error)),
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
        if current.phase().is_suspended() || current.job().is_some() {
            return vec![];
        }
        if current.phase().is_awaiting() && !self.all_children_terminal(node) {
            return vec![];
        }
        if !current.phase().is_awaiting() && current.pending().is_empty() {
            return vec![];
        }
        self.start_round(node)
    }

    fn start_round(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.job().is_some() || current.phase().is_suspended() {
            return vec![];
        }
        let continuation = current.phase().is_awaiting();
        let call = current.spawn().is_some_and(|c| c.is_call());
        let first = current.logged().is_none();

        let effects = self.ensure_spawn(node);
        if !effects.is_empty() {
            return effects;
        }

        if first
            && let Some((parent, upto)) = self.take_fork(node)
            && let Some(stop) = self.record(Context::fork(node, parent, upto))
        {
            return stop;
        }

        if call {
            self.start_tool_call(node, first)
        } else {
            self.start_model_round(node, first, continuation)
        }
    }

    fn start_model_round(&mut self, node: NodeId, first: bool, continuation: bool) -> Vec<Effect> {
        let mut contents = if first {
            self.node_mut(node)
                .and_then(Node::spawn_mut)
                .and_then(Spawn::take_model_content)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if !continuation {
            let mut queued = self.drain_pending(node, &mut contents);
            queue_user_message(node, contents, &mut queued);
            if let Some(stop) = self.record_queued(node, queued) {
                return stop;
            }
        }
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.contexts().is_empty() {
            return vec![];
        }
        self.launch(node, None)
    }

    fn start_tool_call(&mut self, node: NodeId, first: bool) -> Vec<Effect> {
        if !first {
            // 工具节点只运行一次
            return vec![];
        }
        let params = self
            .node_mut(node)
            .and_then(Node::spawn_mut)
            .and_then(Spawn::take_call_args);
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.contexts().is_empty() && params.is_none() {
            return vec![];
        }
        self.launch(node, params)
    }

    fn take_fork(&mut self, node: NodeId) -> Option<(NodeId, String)> {
        let current = self.node_mut(node)?;
        let upto = current.take_fork_upto()?;
        let parent = current.parent()?;
        Some((parent, upto))
    }

    fn drain_pending(&mut self, node: NodeId, contents: &mut Vec<Content>) -> Vec<Context> {
        let pending = self
            .node_mut(node)
            .map(Node::take_pending)
            .unwrap_or_default();
        let mut queued = Vec::new();
        for context in pending {
            if matches!(&context.data, Kind::Message { data, .. } if data.role.is_user()) {
                if let Kind::Message { data, .. } = context.data {
                    contents.extend(data.content);
                }
            } else {
                queued.push(context);
            }
        }
        queued
    }

    fn record_queued(&mut self, node: NodeId, queued: Vec<Context>) -> Option<Vec<Effect>> {
        let mut queued = queued.into_iter();
        for context in queued.by_ref() {
            if let Some(stop) = self.record(context) {
                if let Some(current) = self.node_mut(node) {
                    current.extend_contexts(queued);
                }
                return Some(stop);
            }
        }
        None
    }

    fn launch(&mut self, node: NodeId, params: Option<Value>) -> Vec<Effect> {
        let job = self.next_job_id();
        if let Some(current) = self.node_mut(node) {
            current.set_job(Some(job));
        }
        self.set_phase(node, Phase::Running);
        vec![Effect::Launch { node, params }]
    }

    fn clear_job(&mut self, node: NodeId) {
        if let Some(current) = self.node_mut(node) {
            current.set_job(None);
        }
    }

    fn ensure_spawn(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.logged().is_some() {
            return vec![];
        }
        let spawn = current.spawn().cloned().map(|spawn| match spawn {
            // 模型节点的内容以消息落库, 不重复写进 Spawn
            Spawn::ModelRun(run) => Spawn::ModelRun(ModelRun {
                input: Vec::new(),
                ..run
            }),
            call => call,
        });
        let context = Context::spawn(node, current.parent(), spawn);
        self.publish(&context);
        match self.log.append(&context) {
            Ok(()) => {
                self.set_logged(node, Some(true));
                vec![]
            }
            Err(error) => {
                self.set_logged(node, Some(false));
                self.write_failed(&context, error)
            }
        }
    }

    fn abort_node(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.phase().is_terminal() {
            return vec![];
        }
        let job = current.job();
        let output = node_output(current, "aborted".into());
        let calls = unanswered(current.contexts());
        for call_id in calls {
            let message = Message::new(
                Role::Tool,
                vec![Content::new_tool_result(call_id, json!("aborted"))],
            );
            let context = Context::message_with(node, message, StopReason::Aborted);
            if let Some(stop) = self.record(context) {
                return stop;
            }
        }
        let context = Context::message_with(node, output, StopReason::Aborted);
        if let Some(stop) = self.record(context) {
            return stop;
        }
        self.clear_job(node);
        self.set_phase(node, Phase::Aborted);
        let mut effects = self.deliver(node);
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

    fn record(&mut self, context: Context) -> Option<Vec<Effect>> {
        self.write(&context)
            .map(|error| self.write_failed(&context, error))
    }

    fn record_quiet(&mut self, context: Context) {
        let _ = self.write(&context);
    }

    fn write(&mut self, context: &Context) -> Option<CoreError> {
        self.publish(context);
        let logged = match self.node_mut(context.node) {
            Some(current) => {
                if context.facts() {
                    current.push_context(context.clone());
                }
                current.logged() == Some(true)
            }
            None => false,
        };
        if !logged {
            return None;
        }
        match self.log.append(context) {
            Ok(()) => None,
            Err(error) => {
                log::warn!("[tree] log write failed on node {}: {error}", context.node);
                Some(error)
            }
        }
    }

    fn write_failed(&mut self, context: &Context, error: CoreError) -> Vec<Effect> {
        let node = context.node;
        self.publish(&Context::fault(node, error.to_string()));
        match &context.data {
            Kind::Spawn { .. } | Kind::Fork { .. } => {
                self.set_logged(node, Some(false));
                vec![]
            }
            Kind::Prompt { .. } => vec![],
            Kind::Message { data, .. } => {
                if data.role.is_user() {
                    let message = Message::new(
                        Role::Assistant,
                        vec![Content::new_text(format!(
                            "the user message was not recorded: {error}"
                        ))],
                    );
                    self.record_quiet(Context::message_with(node, message, StopReason::Error));
                    self.fail(node)
                } else if let Some(calls) = tool_calls(data) {
                    for call_id in calls {
                        let message = Message::new(
                            Role::Tool,
                            vec![Content::new_tool_result(
                                call_id,
                                Value::String("the tool was not called".into()),
                            )],
                        );
                        self.record_quiet(Context::message_with(
                            node,
                            message,
                            StopReason::Aborted,
                        ));
                    }
                    self.fail(node)
                } else if data.role.is_tool() {
                    // 工具结果写失败: 继续运行, 节点转内存模式
                    self.set_logged(node, Some(false));
                    vec![]
                } else {
                    let message = Message::new(
                        Role::Assistant,
                        vec![Content::new_text(format!(
                            "the answer was not recorded: {error}"
                        ))],
                    );
                    self.record_quiet(Context::message_with(node, message, StopReason::Error));
                    self.fail(node)
                }
            }
            Kind::Approve { .. }
            | Kind::Select { .. }
            | Kind::Phase { .. }
            | Kind::Delta { .. }
            | Kind::Fault { .. } => vec![],
        }
    }

    fn set_logged(&mut self, node: NodeId, logged: Option<bool>) {
        if let Some(current) = self.node_mut(node) {
            current.set_logged(logged);
        }
    }

    fn set_delivered(&mut self, node: NodeId) {
        if let Some(current) = self.node_mut(node) {
            current.set_delivered(true);
        }
    }

    fn fail(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return vec![];
        };
        if current.phase().is_failed() || current.phase().is_aborted() {
            return vec![];
        }
        let job = current.job();
        self.clear_job(node);
        self.set_phase(node, Phase::Failed);
        let mut effects = self.deliver(node);
        if let Some(job) = job {
            effects.push(Effect::Stop { node, job });
        }
        effects.extend(self.reenter_parent_if_ready(node));
        effects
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
        let Some((output, stop_reason)) = current.contexts().last_message() else {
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
            let context = Context::message_with(parent, message, stop_reason);
            if let Some(current) = self.node_mut(parent) {
                current.push_pending(context);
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
        let message = if call {
            output
        } else if let Some(call_id) = call_id {
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result(
                    call_id,
                    Value::String(output.to_text()),
                )],
            )
        } else {
            output
        };
        let effects = self
            .record(Context::message_with(parent, message, stop_reason))
            .unwrap_or_default();
        self.set_delivered(child);
        effects
    }
}

/// 提示词保持独立, 用户消息合并成一条
fn queue_user_message(node: NodeId, contents: Vec<Content>, queued: &mut Vec<Context>) {
    if !contents.is_empty() {
        queued.push(Context::message(node, Message::new(Role::User, contents)));
    }
}

/// 请求节点以响应交付, 其它节点以文本交付
fn node_output(node: &Node, text: String) -> Message {
    let spawn = node.spawn();
    match (
        spawn.is_some_and(Spawn::is_call),
        spawn.and_then(Spawn::call_id),
    ) {
        (true, Some(call_id)) => Message::new(
            Role::Tool,
            vec![Content::new_tool_result(call_id, Value::String(text))],
        ),
        _ => Message::new(Role::Assistant, vec![Content::new_text(text)]),
    }
}

/// 上下文里没有结果的工具调用
fn unanswered(contexts: &Contexts) -> Vec<String> {
    let mut requests = Vec::new();
    let mut results = HashSet::new();
    for context in contexts.entries() {
        let Kind::Message { data, .. } = &context.data else {
            continue;
        };
        for content in &data.content {
            match content {
                Content::ToolCallReq { call_id, .. } => requests.push(call_id.clone()),
                Content::ToolCallRes { call_id, .. } => {
                    results.insert(call_id.as_str());
                }
                _ => (),
            }
        }
    }
    requests
        .into_iter()
        .filter(|call_id| !results.contains(call_id.as_str()))
        .collect()
}

fn tool_calls(message: &Message) -> Option<Vec<&str>> {
    let calls: Vec<&str> = message
        .content
        .iter()
        .filter_map(|content| match content {
            Content::ToolCallReq { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    (!calls.is_empty()).then_some(calls)
}

fn plan_matches(result: &Message, plan: &Plan) -> bool {
    let mut ids = HashSet::new();
    let planned = || plan.steps.iter().filter_map(Step::call_id);
    result
        .content
        .iter()
        .filter_map(|content| match content {
            Content::ToolCallReq { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .eq(planned())
        && planned().all(|call_id| ids.insert(call_id))
}

fn approval_request(node: &Node) -> Result<Context, String> {
    let Some(Spawn::ToolCall(call)) = node.spawn() else {
        return Err("suspended node is not a tool call".into());
    };
    let Some(params) = call.call_params.as_ref() else {
        return Err("approval input is missing".into());
    };
    Ok(Context::approve(
        node.id(),
        call.call_id.clone(),
        call.tool.clone(),
        params.clone(),
    ))
}

fn background_marker(node_id: NodeId, call_id: &str, suspended: bool) -> Value {
    let status = if suspended {
        "awaits approval"
    } else {
        "is running"
    };
    json!({ "status": format!("the task node {status} in the background. node_id: {node_id}, call_id: {call_id}") })
}
