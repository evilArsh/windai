use super::{
    JobId, Node, NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
};
use crate::tool::{self, Catalog, Mode, Source};
use serde_json::{Value, json};
use wind_ai::{Content, Message, Role};

impl Tree {
    pub fn reduce(&mut self, event: Event, catalog: &Catalog) -> Vec<Effect> {
        let before = self.is_quiescent();
        let mut effects = self.reduce_inner(event, catalog);

        if !before
            && self.is_quiescent()
            && let Some(root) = self.root()
        {
            effects.push(Effect::Publish(TreeEvent::Sealed { root }));
        }

        effects
    }

    fn reduce_inner(&mut self, event: Event, catalog: &Catalog) -> Vec<Effect> {
        if !event.bypasses_entry_absorption()
            && let Some(node) = event.node()
            && self.node(node).is_some_and(|node| node.phase.is_terminal())
            && !event.reopens()
        {
            return Vec::new();
        }
        match event {
            Event::Spawn {
                parent,
                input,
                detached,
                route,
            } => {
                let Some(child_id) =
                    self.insert_node(parent, Phase::Running, route, Some(input), None, detached)
                else {
                    return Vec::new();
                };
                vec![
                    Effect::Publish(TreeEvent::NodeCreated {
                        node: child_id,
                        parent,
                    }),
                    Effect::Launch { node: child_id },
                ]
            }

            Event::Enqueue { node, input } => {
                let Some(current) = self.node_mut(node) else {
                    log::warn!("[tree] enqueue for unknown node ignored: {node}");
                    return Vec::new();
                };
                current.push_pending(input);
                if !current.phase.is_terminal() {
                    return Vec::new();
                }
                self.start_round(node)
            }

            Event::Resume { node } => self.resume(node),

            Event::Abort { node } => {
                let Some(phase) = self.node(node).map(|node| node.phase) else {
                    return Vec::new();
                };
                if phase.is_terminal() {
                    if let Some(current) = self.node_mut(node) {
                        ensure_result(current, "aborted");
                        current.take_pending();
                    }
                    return Vec::new();
                }
                let mut effects = Vec::new();
                for id in self.subtree_post_order(node) {
                    effects.extend(self.abort_node(id));
                }
                effects.extend(self.reenter_parent_if_ready(node));
                effects
            }

            // todo
            Event::Suspended { node, job } => {
                let Some(current) = self.node_mut(node) else {
                    return Vec::new();
                };
                if !current.accepts_report(job) {
                    return Vec::new();
                }
                current.set_job(None);
                current.set_phase(Phase::Suspended);
                vec![Effect::Publish(TreeEvent::PhaseChanged {
                    node,
                    to: Phase::Suspended,
                    error: None,
                })]
            }

            Event::Completed { node, job, result } => {
                self.completed(node, job, result, catalog, Phase::Done, None)
            }

            Event::Failed { node, job, error } => {
                let phase = Phase::Failed;
                match job {
                    None => self.finish_terminal(node, phase, Some(error)),
                    Some(job) => self.completed(
                        node,
                        job,
                        Message::new(Role::Assistant, vec![Content::new_text(error.clone())]),
                        catalog,
                        phase,
                        Some(error),
                    ),
                }
            }

            Event::Aborted { node, job, result } => {
                self.completed(node, job, result, catalog, Phase::Aborted, None)
            }

            Event::Partial { node, job, delta } => {
                if !self
                    .node(node)
                    .is_some_and(|current| current.accepts_report(job))
                {
                    return Vec::new();
                }
                vec![Effect::Publish(TreeEvent::Partial { node, delta })]
            }

            Event::Recovered { node } => {
                let needs_abort = self
                    .node(node)
                    .is_some_and(|node| matches!(node.phase, Phase::Running) && node.job.is_none());
                if needs_abort {
                    self.finish_terminal(node, Phase::Aborted, None)
                } else {
                    let effects = self.resume(node);
                    if effects.is_empty() {
                        self.reenter_parent_if_ready(node)
                    } else {
                        effects
                    }
                }
            }
        }
    }

    fn completed(
        &mut self,
        node: NodeId,
        job: JobId,
        mut result: Message,
        catalog: &Catalog,
        final_phase: Phase,
        error: Option<String>,
    ) -> Vec<Effect> {
        if final_phase != Phase::Done
            && result
                .content
                .iter()
                .any(|content| matches!(content, Content::ToolCallReq { .. }))
        {
            result = result.to_text_content(Role::Assistant);
        }
        // 返回 toolcall 表示节点运行未结束,需要继续执行工具调用
        if final_phase == Phase::Done && has_tool_calls(&result) {
            if !self
                .node(node)
                .is_some_and(|current| current.accepts_report(job))
            {
                return Vec::new();
            }
            let tool_calls = tool_calls_of(&result);
            let mut effects = Vec::new();
            for (call_id, call_name, arguments) in tool_calls {
                effects
                    .extend(self.dispatch_tool_call(node, call_id, call_name, arguments, catalog));
            }
            let spawned = !effects.is_empty();
            if let Some(current) = self.node_mut(node) {
                current.push_pending(result);
                current.set_phase(Phase::Awaiting);
            }
            if !spawned {
                return self.resume(node);
            }
            effects.insert(
                0,
                Effect::Publish(TreeEvent::PhaseChanged {
                    node,
                    to: Phase::Awaiting,
                    error: None,
                }),
            );
            return effects;
        }
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        if !current.accepts_report(job) {
            return Vec::new();
        }
        if has_tool_result(&result) {
            if current.detached {
                // detached 型 tool call 结果组装为普通 Text 结果, 作为下一轮的输入
                current.push_result(result.to_text_content(Role::User));
            } else {
                current.push_result(result);
            }
        } else {
            current.push_context(result.clone());
            current.push_result(result);
        }
        let continue_round = final_phase == Phase::Done && !current.pending.is_empty();
        if continue_round {
            self.start_round(node)
        } else {
            self.finish_terminal(node, final_phase, error)
        }
    }

    fn dispatch_tool_call(
        &mut self,
        node: NodeId,
        call_id: &str,
        call_name: &str,
        arguments: Option<&str>,
        catalog: &Catalog,
    ) -> Vec<Effect> {
        let Some(spec) = catalog.get(call_name) else {
            self.push_pending_call_res(
                node,
                call_id,
                Value::String(format!("unknown tool: {call_name}")),
            );
            return Vec::new();
        };
        // tool_call 参数
        let args = match tool::parse_arguments(arguments) {
            Ok(arguments) => arguments,
            Err(error) => {
                self.push_pending_call_res(node, call_id, Value::String(error.to_string()));
                return Vec::new();
            }
        };
        let mode = args.mode.unwrap_or(Mode::Sync);
        let args_str = args.params.map(|p| p.to_string());
        let (route, input) = match &spec.source {
            Source::Route(route) => (
                route.clone(),
                vec![Content::new_text(args_str.unwrap_or_default())],
            ),
            Source::Builtin(_) => (
                tool::ROUTE_TOOL_CALL.to_string(),
                vec![Content::ToolCallReq {
                    call_id: call_id.to_string(),
                    call_name: call_name.to_string(),
                    call_arguments: args_str,
                }],
            ),
            Source::Mcp { .. } => (
                tool::ROUTE_MCP_CALL.to_string(),
                vec![Content::ToolCallReq {
                    call_id: call_id.to_string(),
                    call_name: call_name.to_string(),
                    call_arguments: args_str,
                }],
            ),
        };

        if mode == Mode::Background {
            self.push_pending_call_res(node, call_id, running_marker(call_id));
        }
        self.spawn(node, Some(route), input, mode == Mode::Background)
    }

    fn spawn(
        &mut self,
        parent: NodeId,
        route: Option<String>,
        input: Vec<Content>,
        detached: bool,
    ) -> Vec<Effect> {
        let Some(child) = self.insert_node(
            Some(parent),
            Phase::Running,
            route,
            Some(input),
            None,
            detached,
        ) else {
            return Vec::new();
        };
        vec![
            Effect::Publish(TreeEvent::NodeCreated {
                node: child,
                parent: Some(parent),
            }),
            Effect::Launch { node: child },
        ]
    }

    fn push_pending_call_res(&mut self, node: NodeId, call_id: &str, content: Value) {
        let Some(current) = self.node_mut(node) else {
            return;
        };
        current.push_pending(Message::new(
            Role::Tool,
            vec![Content::new_tool_result(call_id, content)],
        ));
    }

    fn finish_terminal(
        &mut self,
        node: NodeId,
        phase: Phase,
        error: Option<String>,
    ) -> Vec<Effect> {
        let mut parent = None;
        if let Some(current) = self.node_mut(node) {
            parent = current.parent;
            current.set_job(None);
            current.set_phase(phase);
            let fallback = error.clone().unwrap_or_else(|| phase.to_string());
            ensure_result(current, &fallback);
            let dropped = current.take_pending();
            if !dropped.is_empty() {
                log::warn!(
                    "[tree] {node} reached {phase:?} with {} pending message(s) dropped",
                    dropped.len()
                );
            }
        }
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: phase,
            error,
        })];
        if let Some(parent) = parent {
            effects.extend(self.resume(parent));
        }
        effects
    }

    fn resume(&mut self, node_id: NodeId) -> Vec<Effect> {
        let Some(node) = self.node(node_id) else {
            log::warn!("[tree] resume unknown node ignored: {node_id}");
            return Vec::new();
        };
        let children = node.children.clone();
        let ready = matches!(node.phase, Phase::Awaiting) && !node.pending.is_empty();
        if !ready || !self.children_all_terminal(&children) {
            return Vec::new();
        }

        let mut gathered: Vec<Message> = Vec::new();
        for child in children {
            let Some(node) = self.node_mut(child) else {
                continue;
            };
            if node.phase.is_terminal()
                && let Some(result) = node.take_result()
            {
                gathered.push(result);
            }
        }
        gathered.sort_by_key(pending_rank);
        // Role::User 合并为一条, 排在最后
        let mut users = Vec::new();
        if let Some(node) = self.node_mut(node_id) {
            for message in gathered {
                if message.role == Role::User {
                    users.extend(message.content);
                } else {
                    node.push_pending(message);
                }
            }
            if !users.is_empty() {
                node.push_pending(Message::new(Role::User, users).to_text_content(Role::User));
            }
        }
        self.start_round(node_id)
    }

    fn start_round(&mut self, node: NodeId) -> Vec<Effect> {
        let job = self.next_job_id();
        if let Some(current) = self.node_mut(node) {
            current.set_job(Some(job));
            current.set_phase(Phase::Running);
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
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        if current.phase.is_terminal() {
            ensure_result(current, "aborted");
            current.take_pending();
            return Vec::new();
        }
        current.take_pending();
        // 有存活任务的节点等任务上报 Event::Aborted 后落定
        if current.phase.has_live_job()
            && let Some(job) = current.job
        {
            return vec![Effect::Stop { node, job }];
        }
        current.set_job(None);
        current.set_phase(Phase::Aborted);
        current.push_result(Message::new(
            Role::Assistant,
            vec![Content::new_text("aborted")],
        ));
        vec![Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: Phase::Aborted,
            error: None,
        })]
    }

    fn reenter_parent_if_ready(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(parent) = self.node(child).and_then(|node| node.parent) else {
            return Vec::new();
        };
        self.resume(parent)
    }
}

fn ensure_result(node: &mut Node, fallback: &str) {
    if node.result.is_none() {
        node.push_result(Message::new(
            Role::Assistant,
            vec![Content::new_text(fallback)],
        ));
    }
}

fn has_tool_result(message: &Message) -> bool {
    message.role == Role::Tool
        && message
            .content
            .iter()
            .all(|content| matches!(content, Content::ToolCallRes { .. }))
}

// fn tool_result_of(message: Message) -> Vec<Content> {
//     if message.role == Role::Tool {
//         message
//             .content
//             .into_iter()
//             .filter_map(|content| match content {
//                 Content::ToolCallRes { .. } => Some(content),
//                 _ => None,
//             })
//             .collect()
//     } else {
//         vec![]
//     }
// }

fn has_tool_calls(message: &Message) -> bool {
    message
        .content
        .iter()
        .all(|content| matches!(content, Content::ToolCallReq { .. }))
}

fn tool_calls_of(message: &Message) -> Vec<(&str, &str, Option<&str>)> {
    message
        .content
        .iter()
        .filter_map(|content| match content {
            Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
            } => Some((
                call_id.as_str(),
                call_name.as_str(),
                call_arguments.as_deref(),
            )),
            _ => None,
        })
        .collect()
}

fn running_marker(call_id: &str) -> Value {
    json!({ "status": format!("the task {call_id} is running in the background") })
}

/// 待消费顺序: ToolCallReq, ToolCallRes, 其它, Role::User
fn pending_rank(message: &Message) -> u8 {
    if has_tool_calls(message) {
        0
    } else if has_tool_result(message) {
        1
    } else if message.role == Role::User {
        3
    } else {
        2
    }
}
