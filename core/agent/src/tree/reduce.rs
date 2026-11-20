use super::{
    JobId, NodeId, Phase, Tree,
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
            && self.phase(node).is_some_and(Phase::is_terminal)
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
                let job = self.next_job_id();
                self.set_job(child_id, Some(job));
                vec![
                    Effect::Publish(TreeEvent::NodeCreated {
                        node: child_id,
                        parent,
                    }),
                    Effect::Launch { node: child_id },
                ]
            }

            Event::Enqueue { node, input } => {
                self.push_pending(node, input);
                if self.phase(node).is_none() {
                    log::warn!("[tree] enqueue for unknown node ignored: {node}");
                    return Vec::new();
                }
                if self.phase(node).is_some_and(Phase::is_terminal) {
                    return self.resume(node);
                }
                Vec::new()
            }

            Event::Resume { node } => self.resume(node),

            Event::Abort { node } => {
                let Some(node) = self.node(node) else {
                    return Vec::new();
                };
                if node.phase.is_terminal() {
                    return Vec::new();
                }
                let mut effects = Vec::new();
                for id in self.subtree_post_order(node.id) {
                    if self.phase(id).is_some_and(Phase::is_terminal) {
                        continue;
                    }
                    self.set_job(id, None);
                    self.set_phase(id, Phase::Cancelled);
                    effects.push(Effect::Publish(TreeEvent::PhaseChanged {
                        node: id,
                        to: Phase::Cancelled,
                        error: None,
                    }));

                    let job = self.job_of(id);
                    if let Some(job) = job {
                        effects.push(Effect::Stop { node: id, job });
                    }
                }
                effects
            }

            // todo
            Event::Suspended { node, job } => {
                if !self.accepts_job_report(node, job) {
                    return Vec::new();
                }
                self.set_job(node, None);
                self.set_phase(node, Phase::Suspended);
                vec![Effect::Publish(TreeEvent::PhaseChanged {
                    node,
                    to: Phase::Suspended,
                    error: None,
                })]
            }

            Event::Completed { node, job, result } => {
                self.completed(node, job, result, catalog, Phase::Done)
            }

            Event::Failed { node, job, error } => {
                let phase = Phase::Failed;
                let Some(job) = job else {
                    self.set_job(node, None);
                    self.set_phase(node, phase);
                    vec![Effect::Publish(TreeEvent::PhaseChanged {
                        node,
                        to: phase,
                        error: Some(error),
                    })];
                    return vec![];
                };
                self.completed(
                    node,
                    job,
                    Message::new(Role::Assistant, vec![Content::new_text(error)]),
                    catalog,
                    phase,
                )
            }

            Event::Aborted { node, job, result } => {
                self.completed(node, job, result, catalog, Phase::Aborted)
            }

            Event::Partial { node, job, delta } => {
                if !self.accepts_job_report(node, job) {
                    return Vec::new();
                }
                vec![Effect::Publish(TreeEvent::Partial { node, delta })]
            }

            Event::Recovered { node } => {
                let disposition = match self.phase(node) {
                    Some(Phase::Running) if self.job_of(node).is_none() => Some(Phase::Aborted),
                    _ => None,
                };
                match disposition {
                    Some(phase) => self.finish_terminal(node, phase),
                    None => {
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
    }

    fn completed(
        &mut self,
        node: NodeId,
        job: JobId,
        result: Message,
        catalog: &Catalog,
        final_phase: Phase,
    ) -> Vec<Effect> {
        if self.job_of(node) != Some(job) {
            return Vec::new();
        }
        if !self.accepts_job_report(node, job) {
            return Vec::new();
        }
        // 返回 toolcall 表示节点运行未结束,需要继续执行工具调用
        if has_tool_calls(&result) {
            let mut effects = Vec::new();
            let phase = Phase::Awaiting;
            let tool_calls = tool_calls_of(&result);
            for (call_id, call_name, arguments) in tool_calls {
                effects
                    .extend(self.dispatch_tool_call(node, call_id, call_name, arguments, catalog));
            }
            self.push_pending(node, result);
            self.set_phase(node, phase);
            effects.push(Effect::Publish(TreeEvent::PhaseChanged {
                node,
                to: phase,
                error: None,
            }));

            effects
        } else if has_tool_result(&result) {
            if self.is_detached(node) {
                // detached 型 tool call 结果组装为普通 Text 结果, 作为下一轮的输入
                self.push_result(node, result.to_text_content(Role::User));
            } else {
                self.push_result(node, result);
            }
            self.finish_terminal(node, final_phase)
        } else {
            self.push_context(node, result.clone());
            // todo 优化?,不存副本,设置标志位,从contexts取last
            // 该节点的运行结果, 父节点取
            self.push_result(node, result);
            self.finish_terminal(node, final_phase)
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
        let args_str = args.params.and_then(|p| Some(p.to_string()));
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
            self.push_pending_call_res(node, call_id, running_marker(&call_id));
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
        let job = self.next_job_id();
        self.set_job(child, Some(job));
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
        current.pending.push(Message::new(
            Role::Tool,
            vec![Content::new_tool_result(call_id, content)],
        ));
    }

    fn finish_terminal(&mut self, node: NodeId, phase: Phase) -> Vec<Effect> {
        self.set_job(node, None);
        self.set_phase(node, phase);
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: phase,
            error: None,
        })];
        effects.extend(self.reenter_parent_if_ready(node));
        effects
    }

    fn accepts_job_report(&self, node: NodeId, job: JobId) -> bool {
        self.job_of(node) == Some(job) && matches!(self.phase(node), Some(Phase::Running))
    }

    fn start_round(&mut self, node: NodeId) -> Vec<Effect> {
        let job = self.next_job_id();
        self.set_job(node, Some(job));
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

    fn resume(&mut self, node_id: NodeId) -> Vec<Effect> {
        let Some(node) = self.node(node_id) else {
            log::warn!("Resume node {node_id} not existed!");
            return vec![];
        };
        if !self.all_children_terminal(node.id) {
            return Vec::new();
        }
        // todo: 将所有已完成的子节点的result取出设置成本node的pending列表,然后开启下一轮
        // 1. 需要排序: ToolCallReq 一定排在前面, ToolCallRes 其次,其它排在后面,位置随意
        // 2. detached 节点如果也完成了,也将result数据take并放到pending列表,否则忽略这种类型的节点数据
        // 3. 将所有Role::User消息合并,并放到最后
        self.start_round(node.id)
    }

    fn reenter_parent_if_ready(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(parent) = self.node(child).and_then(|node| node.parent) else {
            return Vec::new();
        };
        self.resume(parent)
    }
}

fn has_tool_result(message: &Message) -> bool {
    message.role == Role::Tool
        && message
            .content
            .iter()
            .all(|content| matches!(content, Content::ToolCallRes { .. }))
}
fn tool_result_of(message: Message) -> Vec<Content> {
    if message.role == Role::Tool {
        message
            .content
            .into_iter()
            .filter_map(|content| match content {
                Content::ToolCallRes { .. } => Some(content),
                _ => None,
            })
            .collect()
    } else {
        return vec![];
    }
}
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
