use super::{
    NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
    has_tool_calls, has_tool_result,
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
        match event {
            Event::Enqueue { node, input } => {
                let mut effects = Vec::new();
                let node = match node.filter(|id| self.node(*id).is_some()) {
                    Some(node) => node,
                    None => match self.root() {
                        Some(root) => root,
                        None => {
                            let Some(root) =
                                self.insert_node(None, Phase::Done, None, None, None, false)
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
                if !current.phase.is_terminal() {
                    return effects;
                }
                effects.extend(self.start_round(node));
                effects
            }

            Event::Resume { node } => self.resume(node),

            // todo
            Event::Abort { node } => {
                let Some(phase) = self.node(node).map(|node| node.phase) else {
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

            // todo
            Event::Suspended { node, job } => {
                let Some(current) = self.node_mut(node) else {
                    return Vec::new();
                };
                current.set_job(None);
                current.set_phase(Phase::Suspended);
                vec![Effect::Publish(TreeEvent::PhaseChanged {
                    node,
                    to: Phase::Suspended,
                    error: None,
                })]
            }

            Event::Completed { node, result, .. } => {
                if let Some(node) = self.node(node)
                    && node.phase.is_aborted()
                {
                    return vec![];
                }
                self.completed(node, result, catalog, Phase::Done, None)
            }

            Event::Failed { node, job, error } => {
                if let Some(node) = self.node(node)
                    && node.phase.is_aborted()
                {
                    return vec![];
                }
                let phase = Phase::Failed;
                let Some(current) = self.node_mut(node) else {
                    return vec![];
                };
                match job {
                    None => {
                        current.error = Some(error.clone());
                        current.set_job(None);
                        current.set_phase(phase);
                        return vec![Effect::Publish(TreeEvent::PhaseChanged {
                            node,
                            to: phase,
                            error: Some(error),
                        })];
                    }
                    Some(_) => {
                        let result = match &current.task_id {
                            Some(task_id) => Message::new(
                                Role::Tool,
                                vec![Content::new_tool_result(
                                    task_id,
                                    Value::String(error.clone()),
                                )],
                            ),
                            None => Message::new(
                                Role::Assistant,
                                vec![Content::new_text(error.clone())],
                            ),
                        };
                        self.completed(node, result, catalog, phase, Some(error))
                    }
                }
            }

            Event::Partial { node, delta, .. } => {
                vec![Effect::Publish(TreeEvent::Partial { node, delta })]
            }

            Event::Recovered { node } => {
                todo!()
                // let needs_abort = self
                //     .node(node)
                //     .is_some_and(|node| matches!(node.phase, Phase::Running) && node.job.is_none());
                // if needs_abort {
                //     self.finish_terminal(node, Phase::Aborted, None)
                // } else {
                //     let effects = self.resume(node);
                //     if effects.is_empty() {
                //         self.reenter_parent_if_ready(node)
                //     } else {
                //         effects
                //     }
                // }
            }
        }
    }

    fn completed(
        &mut self,
        node: NodeId,
        result: Message,
        catalog: &Catalog,
        final_phase: Phase,
        error: Option<String>,
    ) -> Vec<Effect> {
        if self.node(node).is_none() {
            return vec![];
        }

        // 返回 toolcall 表示节点运行未结束,需要继续执行工具调用
        if has_tool_calls(&result) {
            let tool_calls = tool_calls_of(&result);
            let mut effects = Vec::new();
            for (call_id, call_name, arguments) in tool_calls {
                effects
                    .extend(self.dispatch_tool_call(node, call_id, call_name, arguments, catalog));
            }
            if let Some(current) = self.node_mut(node) {
                current.push_pending(result);
                current.set_phase(Phase::Awaiting);
            }
            if effects.is_empty() {
                return self.resume(node);
            }
            effects.push(Effect::Publish(TreeEvent::PhaseChanged {
                node,
                to: Phase::Awaiting,
                error: None,
            }));
            return effects;
        }
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        current.push_context(result.clone());
        // builtin tool call res
        if has_tool_result(&result) {
            if current.detached {
                // detached 型 tool call 结果组装为普通 Text 结果, 作为下一轮的输入
                current.set_result(result.to_text_content(Role::User));
            } else {
                current.set_result(result);
            }
        }
        // non-builtin tool: other route(llm ...), 手动组装
        else {
            if current.detached {
                current.set_result(result.to_text_content(Role::User));
            } else {
                if let Some(task_id) = current.task_id.as_ref() {
                    current.set_result(Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(
                            task_id,
                            Value::String(result.to_text()),
                        )],
                    ));
                } else {
                    // root node
                }
            }
        }
        if !current.pending.is_empty() {
            self.start_round(node)
        } else {
            let mut eff = vec![Effect::Publish(TreeEvent::PhaseChanged {
                node,
                to: final_phase,
                error,
            })];
            eff.extend(self.reenter_parent_if_ready(node));
            eff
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
        self.spawn(
            node,
            Some(route),
            Some(call_id.to_string()),
            input,
            mode == Mode::Background,
        )
    }

    fn spawn(
        &mut self,
        parent: NodeId,
        route: Option<String>,
        task_id: Option<String>,
        input: Vec<Content>,
        detached: bool,
    ) -> Vec<Effect> {
        let Some(child) = self.insert_node(
            Some(parent),
            Phase::Running,
            task_id,
            route,
            Some(input),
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

    fn resume(&mut self, node_id: NodeId) -> Vec<Effect> {
        let Some(node) = self.node(node_id) else {
            log::warn!("[tree] resume unknown node ignored: {node_id}");
            return Vec::new();
        };
        if !node.phase.is_terminal() {
            return Vec::new();
        }
        if !self.all_children_terminal(node_id) {
            return vec![];
        }
        let is_pending_ready = node.pending.is_empty();
        let children = node.children.clone();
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
        if gathered.is_empty() && !is_pending_ready {
            return vec![];
        }
        if let Some(node) = self.node_mut(node_id) {
            for message in gathered {
                node.push_pending(message);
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
        // 1. 如果pending中有 ToolCallReq, 则构造对应的ToolCallRes放入pending,再构造一个Assistant消息放入result,
        // 然后将pending中的 ToolCallReq,ToolCallRes消息,和result中的消息复制一份,放入上下文contexts,注意:pending中其它类型消息不动,原来构造的result消息不动,提供给父节点的 
        // 2. 判断route: 非builtin,mcp型路由,都构造Assistant消息, 没有route视为llm型.
        //  否则判断task_id, 没有时视为根节点,构造Assistant消息, 否则构造Tool, 将构造的消息放入result,并复制一份到上下文,注意root不需要放入到result,因为没有父节点会消费他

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
