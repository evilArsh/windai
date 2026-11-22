use super::{
    NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
    has_tool_calls, has_tool_result,
};
use crate::tool::{self, Catalog, Mode, ROUTE_MCP_CALL, ROUTE_TOOL_CALL, Source};
use serde_json::{Value, json};
use std::mem;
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
            Event::Suspended { node, job: _ } => {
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
                        vec![Effect::Publish(TreeEvent::PhaseChanged {
                            node,
                            to: phase,
                            error: Some(error),
                        })]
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

            Event::Recovered { node: _ } => {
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

    /// 中止节点
    ///
    /// 为未配对的 ToolCallReq 补 "aborted" 结果, 再将这些 ToolCallReq 与 ToolCallRes 按请求在前的顺序移入 contexts,
    ///
    /// 其余 pending 留在原地; tool/mcp 路由且带 task_id 时以 Tool 结果回报该 task_id, 否则回报 Assistant "aborted";
    ///
    /// 根节点没有父节点消费, 不写 result
    fn abort_node(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return Vec::new();
        };
        if current.phase.is_terminal() {
            return Vec::new();
        }
        let children = current.children.clone();
        let mut gathered = Vec::new();
        for child in children {
            if let Some(child) = self.node_mut(child)
                && child.phase.is_terminal()
                && let Some(result) = child.take_result()
            {
                gathered.push(result);
            }
        }
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        current.pending.extend(gathered);
        let call_ids: Vec<String> = current
            .pending
            .iter()
            .flat_map(tool_calls_of)
            .map(|(call_id, _, _)| call_id.to_string())
            .collect();
        let has_pending_calls = !call_ids.is_empty();
        for call_id in call_ids {
            let has_result = current.pending.iter().any(|message| {
                message.content.iter().any(|content| {
                    matches!(content, Content::ToolCallRes { call_id: id, .. } if id == &call_id)
                })
            });
            if !has_result {
                current.push_pending(Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(call_id, json!("aborted"))],
                ));
            }
        }
        let (mut tool_messages, pending): (Vec<_>, Vec<_>) = mem::take(&mut current.pending)
            .into_iter()
            .partition(|message| {
                message.content.iter().any(|content| {
                    matches!(
                        content,
                        Content::ToolCallReq { .. } | Content::ToolCallRes { .. }
                    )
                })
            });
        tool_messages.sort_by_key(|message| tool_calls_of(message).is_empty());
        current.pending = pending;
        current.contexts.extend(tool_messages);
        let result = if !has_pending_calls
            && matches!(
                current.route.as_deref(),
                Some(ROUTE_TOOL_CALL | ROUTE_MCP_CALL)
            )
            && let Some(task_id) = &current.task_id
        {
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result(task_id, json!("aborted"))],
            )
        } else {
            Message::new(Role::Assistant, vec![Content::new_text("aborted")])
        };
        current.push_context(result.clone());
        current.result = current.parent.map(|_| {
            if current.detached {
                result.to_text_content(Role::User)
            } else {
                result
            }
        });
        current.error = None;
        current.set_phase(Phase::Aborted);
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: Phase::Aborted,
            error: None,
        })];
        if let Some(job) = current.job.take() {
            effects.push(Effect::Stop { node, job });
        }
        effects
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abort_stops_job_and_keeps_unrelated_pending() {
        let mut tree = Tree::new();
        let root = tree
            .insert_node(None, Phase::Running, None, None, None, false)
            .unwrap();
        let input = Message::new(Role::User, vec![Content::new_text("next request")]);
        let notice = Message::new(Role::Assistant, vec![Content::new_text("notice")]);
        let current = tree.node_mut(root).unwrap();
        let job = current.job.unwrap();
        current.push_pending(input.clone());
        current.push_pending(notice.clone());
        current.error = Some("previous failure".to_string());

        let effects = tree.abort_node(root);

        assert!(matches!(effects.as_slice(), [
            Effect::Stop { node, job: stopped },
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Aborted, error: None }),
        ] if *node == root && *changed == root && *stopped == job));
        let current = tree.node(root).unwrap();
        assert_eq!(current.phase, Phase::Aborted);
        assert_eq!(current.job, None);
        assert_eq!(current.error, None);
        assert_eq!(current.pending, vec![input, notice]);
        assert!(current.result.is_none());
        assert_eq!(current.contexts.len(), 1);
        assert_eq!(current.contexts[0].role, Role::Assistant);
        assert!(
            matches!(current.contexts[0].content.as_slice(), [Content::Text { content }] if !content.is_empty())
        );
        assert!(tree.abort_node(root).is_empty());
        assert_eq!(tree.node(root).unwrap().contexts.len(), 1);
    }

    #[test]
    fn abort_result_uses_route_and_task_id() {
        for (route, task_id, role) in [
            (None, Some("task"), Role::Assistant),
            (Some("ocr"), Some("task"), Role::Assistant),
            (Some(ROUTE_TOOL_CALL), Some("task"), Role::Tool),
            (Some(ROUTE_MCP_CALL), Some("task"), Role::Tool),
            (Some(ROUTE_TOOL_CALL), None, Role::Assistant),
            (Some(ROUTE_MCP_CALL), None, Role::Assistant),
        ] {
            let mut tree = Tree::new();
            let root = tree
                .insert_node(None, Phase::Awaiting, None, None, None, false)
                .unwrap();
            let child = tree
                .insert_node(
                    Some(root),
                    Phase::Suspended,
                    task_id.map(str::to_string),
                    route.map(str::to_string),
                    None,
                    false,
                )
                .unwrap();
            tree.node_mut(child).unwrap().job = None;

            let effects = tree.abort_node(child);

            assert_eq!(effects.len(), 1);
            let current = tree.node(child).unwrap();
            let result = current.result.as_ref().unwrap();
            assert_eq!(result.role, role);
            assert_eq!(current.contexts, vec![result.clone()]);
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
            .insert_node(None, Phase::Awaiting, None, None, None, false)
            .unwrap();
        let mut calls = Message::new(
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
        calls.content.insert(0, Content::new_text("calling tools"));
        let mut done = Message::new(
            Role::Tool,
            vec![Content::new_tool_result("done", json!(42))],
        );
        done.push(Content::new_text("completed"));
        let input = Message::new(Role::User, vec![Content::new_text("next")]);
        tree.node_mut(root).unwrap().pending = vec![input.clone(), done.clone(), calls.clone()];

        tree.abort_node(root);

        let current = tree.node(root).unwrap();
        assert_eq!(current.pending, vec![input]);
        assert_eq!(current.contexts.len(), 4);
        assert_eq!(current.contexts[0], calls);
        assert_eq!(current.contexts[1], done);
        assert!(
            matches!(current.contexts[2].content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "waiting")
        );
        assert_eq!(current.contexts[3].role, Role::Assistant);
        assert!(current.result.is_none());
    }

    #[test]
    fn abort_subtree_collects_child_results_and_stops_background_jobs() {
        let mut tree = Tree::new();
        let root = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false)
            .unwrap();
        let child = tree
            .insert_node(
                Some(root),
                Phase::Done,
                Some("done".to_string()),
                None,
                None,
                false,
            )
            .unwrap();
        let done = Message::new(
            Role::Tool,
            vec![Content::new_tool_result("done", json!(42))],
        );
        tree.node_mut(child).unwrap().result = Some(done.clone());
        let background = tree
            .insert_node(
                Some(root),
                Phase::Running,
                Some("background".to_string()),
                Some(ROUTE_MCP_CALL.to_string()),
                None,
                true,
            )
            .unwrap();
        tree.push_pending_call_res(root, "background", running_marker("background"));

        let effects = tree.reduce(Event::Abort { node: root }, &Catalog::default());

        assert_eq!(tree.node(child).unwrap().phase, Phase::Done);
        assert!(tree.node(child).unwrap().result.is_none());
        assert_eq!(tree.node(background).unwrap().phase, Phase::Aborted);
        assert!(tree.node(root).unwrap().contexts.contains(&done));
        let stops: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Stop { node, .. } => Some(*node),
                _ => None,
            })
            .collect();
        assert_eq!(stops, vec![background, root]);
        let current = tree.node(root).unwrap();
        assert_eq!(current.pending.len(), 1);
        assert_eq!(current.pending[0].role, Role::User);
        assert_eq!(current.contexts.iter().flat_map(|message| &message.content).filter(|content| {
            matches!(content, Content::ToolCallRes { call_id, .. } if call_id == "background")
        }).count(), 1);
    }

    #[test]
    fn abort_ignores_missing_and_terminal_nodes() {
        let mut tree = Tree::new();
        assert!(tree.abort_node(99).is_empty());
        for phase in [Phase::Done, Phase::Failed, Phase::Aborted] {
            let node = tree
                .insert_node(None, phase, None, None, None, false)
                .unwrap();
            let result = Message::new(Role::Assistant, vec![Content::new_text("finished")]);
            tree.node_mut(node).unwrap().result = Some(result.clone());
            assert!(tree.abort_node(node).is_empty());
            let current = tree.node(node).unwrap();
            assert_eq!(current.phase, phase);
            assert_eq!(current.result.as_ref(), Some(&result));
            assert!(current.contexts.is_empty());
        }
    }
}
