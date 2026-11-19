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
                    return self.drain_pending(node);
                }
                Vec::new()
            }

            Event::Resume { node } => self.resume(node),

            Event::CancelRequest { node } => {
                if self.phase(node).is_none_or(Phase::is_terminal) {
                    return Vec::new();
                }
                let mut effects = Vec::new();
                for id in self.subtree_post_order(node) {
                    if self.phase(id).is_some_and(Phase::is_terminal) {
                        self.clear_pending(id);
                        continue;
                    }
                    let job = self.job_of(id);
                    self.close_dangling_calls(id, "cancelled");
                    self.set_job(id, None);
                    self.set_phase(id, Phase::Cancelled);
                    self.clear_pending(id);
                    self.clear_result(id);
                    effects.push(Effect::Publish(TreeEvent::PhaseChanged {
                        node: id,
                        to: Phase::Cancelled,
                    }));
                    if let Some(job) = job {
                        effects.push(Effect::Stop { node: id, job });
                    }
                }
                effects.extend(self.reenter_parent_if_ready(node));
                effects
            }

            Event::Suspended { node, job } => {
                if !self.accepts_job_report(node, job) {
                    return Vec::new();
                }
                self.set_job(node, None);
                self.set_phase(node, Phase::Suspended);
                vec![Effect::Publish(TreeEvent::PhaseChanged {
                    node,
                    to: Phase::Suspended,
                })]
            }

            Event::Completed { node, job, result } => {
                if !self.accepts_job_report(node, job) {
                    return Vec::new();
                }
                self.dispatch(node, result, catalog)
            }

            Event::Failed { node, job, error } => {
                if let Some(job) = job
                    && !self.accepts_job_report(node, job)
                {
                    return Vec::new();
                }
                self.close_dangling_calls(node, &error);
                self.clear_pending(node);
                self.push_result(
                    node,
                    Message::new(Role::Assistant, vec![Content::new_text(error)]),
                );
                self.finish_terminal(node, Phase::Failed)
            }

            Event::Partial { node, job, delta } => {
                if !self.accepts_job_report(node, job) {
                    return Vec::new();
                }
                vec![Effect::Publish(TreeEvent::Partial { node, delta })]
            }

            Event::Aborted { node, job } => {
                if self.job_of(node) != Some(job) {
                    return Vec::new();
                }
                self.close_dangling_calls(node, "aborted");
                self.clear_pending(node);
                self.clear_result(node);
                self.finish_terminal(node, Phase::Aborted)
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

    fn dispatch(&mut self, node: NodeId, result: Message, catalog: &Catalog) -> Vec<Effect> {
        let calls = calls_of(&result);
        self.push_result(node, result.clone());
        if calls.is_empty() {
            return self.finish_terminal(node, Phase::Done);
        }
        self.push_context(node, result);

        let mut effects = Vec::new();
        for (call_id, call_name, arguments) in &calls {
            effects.extend(self.dispatch_call(node, call_id, call_name, arguments, catalog));
        }

        if self.barrier_children(node).is_empty() {
            effects.extend(self.finish_terminal(node, Phase::Done));
            return effects;
        }
        self.set_phase(node, Phase::Awaiting);
        effects.push(Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: Phase::Awaiting,
        }));
        effects
    }

    fn dispatch_call(
        &mut self,
        node: NodeId,
        call_id: &str,
        call_name: &str,
        arguments: &str,
        catalog: &Catalog,
    ) -> Vec<Effect> {
        let Some(spec) = catalog.get(call_name) else {
            self.write_slot(
                node,
                call_id,
                Value::String(format!("unknown tool: {call_name}")),
            );
            return Vec::new();
        };
        let mut arguments = match parse_arguments(arguments) {
            Ok(arguments) => arguments,
            Err(error) => {
                self.write_slot(node, call_id, Value::String(error));
                return Vec::new();
            }
        };
        let mode = spec.take_mode(&mut arguments);

        let (route, input) = match &spec.source {
            Source::Route(route) => (
                route.clone(),
                vec![Content::new_text(arguments.to_string())],
            ),
            Source::Builtin(_) => (
                tool::ROUTE_TOOL_CALL.to_string(),
                vec![Content::ToolCallReq {
                    call_id: call_id.to_string(),
                    call_name: call_name.to_string(),
                    call_arguments: arguments.to_string(),
                }],
            ),
            Source::Mcp { .. } => (
                tool::ROUTE_MCP_CALL.to_string(),
                vec![Content::ToolCallReq {
                    call_id: call_id.to_string(),
                    call_name: call_name.to_string(),
                    call_arguments: arguments.to_string(),
                }],
            ),
        };

        self.write_slot(node, call_id, running_marker());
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

    /// 待消费列表中的调用槽位, 按 call_id 定位
    fn write_slot(&mut self, node: NodeId, call_id: &str, content: Value) {
        let Some(current) = self.node_mut(node) else {
            return;
        };
        let slot = current.pending.iter_mut().find(
            |entry| matches!(entry, Content::ToolCallRes { call_id: id, .. } if id == call_id),
        );
        match slot {
            Some(slot) => *slot = Content::new_tool_result(call_id, content),
            None => current
                .pending
                .push(Content::new_tool_result(call_id, content)),
        }
    }

    fn is_running_slot(&self, node: NodeId, call_id: &str) -> bool {
        self.node(node).is_some_and(|current| {
            current.pending.iter().any(|entry| {
                matches!(entry, Content::ToolCallRes { call_id: id, content }
                    if id == call_id && *content == running_marker())
            })
        })
    }

    /// 本轮调用在上下文末尾的 assistant 消息中, 顺序即子节点生成顺序
    fn last_calls(&self, node: NodeId) -> Vec<String> {
        let Some(last) = self.node(node).and_then(|current| current.contexts.last()) else {
            return Vec::new();
        };
        calls_of(last)
            .into_iter()
            .map(|(call_id, ..)| call_id)
            .collect()
    }

    fn last_children(&self, node: NodeId, count: usize) -> Vec<NodeId> {
        let Some(current) = self.node(node) else {
            return Vec::new();
        };
        let start = current.children.len().saturating_sub(count);
        current.children[start..].to_vec()
    }

    fn collect(&mut self, node: NodeId) {
        let running: Vec<String> = self
            .last_calls(node)
            .into_iter()
            .filter(|call_id| self.is_running_slot(node, call_id))
            .collect();
        let batch = self.last_children(node, running.len());

        for (call_id, child) in running.iter().zip(batch) {
            if self.is_detached(child) {
                continue;
            }
            let content = self.result_value(child);
            self.write_slot(node, call_id, content);
            self.clear_result(child);
        }
    }

    fn result_value(&self, child: NodeId) -> Value {
        let Some(current) = self.node(child) else {
            return Value::String("the call did not complete".to_string());
        };
        let Some(result) = &current.result else {
            return Value::String(format!(
                "the call did not complete: {}",
                current.phase.as_ref()
            ));
        };
        if let Some(content) = result.content.iter().find_map(|content| match content {
            Content::ToolCallRes { content, .. } => Some(content.clone()),
            _ => None,
        }) {
            return content;
        }
        let text: String = result
            .content
            .iter()
            .filter_map(|content| match content {
                Content::Text { content } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        if text.is_empty() {
            serde_json::to_value(&result.content).unwrap_or(Value::Null)
        } else {
            Value::String(text)
        }
    }

    /// 后台结果以文本追加, 不占用调用槽位
    fn merge_background(&mut self, child: NodeId, parent: NodeId) {
        let content = match self.result_value(child) {
            Value::String(text) => Content::new_text(text),
            value => Content::new_text(value.to_string()),
        };
        self.push_pending(parent, vec![content]);
        self.clear_result(child);
    }

    /// 悬空工具调用的补答
    fn close_dangling_calls(&mut self, node: NodeId, error: &str) {
        let Some(last) = self.node(node).and_then(|current| current.contexts.last()) else {
            return;
        };
        let answers: Vec<Content> = calls_of(last)
            .into_iter()
            .map(|(call_id, ..)| Content::new_tool_result(call_id, json!({ "error": error })))
            .collect();
        if answers.is_empty() {
            return;
        }
        self.push_context(node, Message::new(Role::Tool, answers));
    }

    fn has_live_detached(&self, node: NodeId) -> bool {
        self.node(node).is_some_and(|current| {
            current.children.iter().any(|child| {
                self.is_detached(*child) && !self.phase(*child).is_some_and(Phase::is_terminal)
            })
        })
    }

    fn finish_terminal(&mut self, node: NodeId, phase: Phase) -> Vec<Effect> {
        self.set_job(node, None);
        self.set_phase(node, phase);
        let drained = self.drain_pending(node);
        if !drained.is_empty() {
            return drained;
        }
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged { node, to: phase })];
        effects.extend(self.reenter_parent_if_ready(node));
        effects
    }

    fn accepts_job_report(&self, node: NodeId, job: JobId) -> bool {
        self.job_of(node) == Some(job) && matches!(self.phase(node), Some(Phase::Running))
    }

    fn drain_pending(&mut self, node: NodeId) -> Vec<Effect> {
        if self
            .node(node)
            .is_none_or(|current| current.pending.is_empty())
        {
            return Vec::new();
        }
        if self.has_live_detached(node) {
            return Vec::new();
        }
        self.start_round(node)
    }

    fn start_round(&mut self, node: NodeId) -> Vec<Effect> {
        let job = self.next_job_id();
        self.set_job(node, Some(job));
        self.set_phase(node, Phase::Running);
        vec![
            Effect::Publish(TreeEvent::PhaseChanged {
                node,
                to: Phase::Running,
            }),
            Effect::Launch { node },
        ]
    }

    fn resume(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(phase) = self.phase(node).copied() else {
            return Vec::new();
        };
        if phase.is_terminal() {
            return self.drain_pending(node);
        }
        if phase != Phase::Awaiting || !self.all_children_terminal(node) {
            return Vec::new();
        }
        self.collect(node);
        self.start_round(node)
    }

    fn reenter_parent_if_ready(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(parent) = self.node(child).and_then(|node| node.parent) else {
            return Vec::new();
        };
        if self.is_detached(child) {
            self.merge_background(child, parent);
        }
        self.resume(parent)
    }
}

fn calls_of(message: &Message) -> Vec<(String, String, String)> {
    message
        .content
        .iter()
        .filter_map(|content| match content {
            Content::ToolCallReq {
                call_id,
                call_name,
                call_arguments,
            } => Some((call_id.clone(), call_name.clone(), call_arguments.clone())),
            _ => None,
        })
        .collect()
}

fn running_marker() -> Value {
    json!({ "status": "running" })
}

fn parse_arguments(arguments: &str) -> std::result::Result<Value, String> {
    if arguments.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))
}

#[cfg(test)]
mod tests {
    use super::super::{JobId, NodeId, Phase, Tree};
    use super::{Effect, Event, TreeEvent};
    use crate::error::Result;
    use crate::tool::{Catalog, Mode, Spec, builtin::Builtin};
    use serde_json::Value;
    use std::sync::Arc;
    use wind_ai::{Content, Message, Role};

    struct Tool {
        name: &'static str,
        mode: Mode,
    }

    #[async_trait::async_trait]
    impl Builtin for Tool {
        fn name(&self) -> &str {
            self.name
        }

        fn mode(&self) -> Mode {
            self.mode
        }

        async fn call(&self, arguments: Value) -> Result<Value> {
            Ok(arguments)
        }
    }

    fn catalog(tools: &[(&'static str, Mode)]) -> Catalog {
        let mut catalog = Catalog::new();
        for (name, mode) in tools {
            catalog
                .register(Spec::builtin(Arc::new(Tool { name, mode: *mode })))
                .expect("tool");
        }
        catalog
    }

    fn message(text: &str) -> Message {
        Message::new(Role::Assistant, vec![Content::new_text(text)])
    }

    fn call(call_id: &str, call_name: &str, arguments: &str) -> Content {
        Content::ToolCallReq {
            call_id: call_id.to_string(),
            call_name: call_name.to_string(),
            call_arguments: arguments.to_string(),
        }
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

    fn running(tree: &mut Tree) -> NodeId {
        let node = tree
            .insert_node(None, Phase::Running, None, None, None, false)
            .expect("node");
        let job = tree.next_job_id();
        tree.set_job(node, Some(job));
        node
    }

    fn job_of(tree: &Tree, node: NodeId) -> JobId {
        tree.job_of(node).expect("job")
    }

    /// 模拟 handler 的 launch 取走输入
    fn consume_input(tree: &mut Tree, node: NodeId) {
        tree.take_pending(node);
    }

    fn slots(tree: &Tree, node: NodeId) -> Vec<(String, Value)> {
        tree.node(node)
            .expect("node")
            .pending
            .iter()
            .filter_map(|content| match content {
                Content::ToolCallRes { call_id, content } => {
                    Some((call_id.clone(), content.clone()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_finished_node_restarts_with_the_pending_input_it_still_holds() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let node = running(&mut tree);
        tree.push_pending(node, vec![Content::new_text("second")]);

        let effects = tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: message("done"),
            },
            &catalog,
        );

        assert_eq!(launched(&effects), vec![node]);
        assert_eq!(tree.phase(node), Some(&Phase::Running));
        assert_eq!(tree.node(node).expect("node").pending.len(), 1);
    }

    #[test]
    fn a_node_that_still_holds_input_reports_no_terminal_phase() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let node = running(&mut tree);
        tree.push_pending(node, vec![Content::new_text("second")]);

        let effects = tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: message("done"),
            },
            &catalog,
        );

        assert!(!effects.iter().any(|effect| matches!(
            effect,
            Effect::Publish(TreeEvent::PhaseChanged {
                to: Phase::Done,
                ..
            })
        )));
    }

    #[test]
    fn a_child_that_restarts_does_not_release_its_parent() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false)
            .expect("parent");
        let child = tree
            .insert_node(Some(parent), Phase::Running, None, None, None, false)
            .expect("child");
        let job = tree.next_job_id();
        tree.set_job(child, Some(job));
        tree.push_pending(child, vec![Content::new_text("second")]);

        let effects = tree.reduce(
            Event::Completed {
                node: child,
                job,
                result: message("done"),
            },
            &catalog,
        );

        assert_eq!(launched(&effects), vec![child]);
        assert_eq!(tree.phase(parent), Some(&Phase::Awaiting));
    }

    #[test]
    fn a_finished_node_without_input_reports_done_and_releases_its_parent() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false)
            .expect("parent");
        let child = tree
            .insert_node(Some(parent), Phase::Running, None, None, None, false)
            .expect("child");
        let job = tree.next_job_id();
        tree.set_job(child, Some(job));

        let effects = tree.reduce(
            Event::Completed {
                node: child,
                job,
                result: message("done"),
            },
            &catalog,
        );

        assert_eq!(tree.phase(child), Some(&Phase::Done));
        assert_eq!(tree.phase(parent), Some(&Phase::Running));
        assert_eq!(launched(&effects), vec![parent]);
    }

    #[test]
    fn two_calls_spawn_two_children_and_wait() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let node = running(&mut tree);

        let effects = tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: Message::new(
                    Role::Assistant,
                    vec![call("a", "echo", "{}"), call("b", "echo", "{}")],
                ),
            },
            &catalog,
        );

        assert_eq!(tree.phase(node), Some(&Phase::Awaiting));
        let children = tree.node(node).expect("node").children.clone();
        assert_eq!(children.len(), 2);
        assert!(!tree.is_detached(children[0]));
        assert_eq!(launched(&effects), children);
    }

    #[test]
    fn sync_results_replace_the_slots_in_call_order() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let node = running(&mut tree);
        tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: Message::new(
                    Role::Assistant,
                    vec![call("a", "echo", "{}"), call("b", "echo", "{}")],
                ),
            },
            &catalog,
        );
        let children = tree.node(node).expect("node").children.clone();
        for child in &children {
            consume_input(&mut tree, *child);
        }

        tree.reduce(
            Event::Completed {
                node: children[1],
                job: job_of(&tree, children[1]),
                result: message("second"),
            },
            &catalog,
        );
        assert_eq!(tree.phase(node), Some(&Phase::Awaiting));

        let effects = tree.reduce(
            Event::Completed {
                node: children[0],
                job: job_of(&tree, children[0]),
                result: message("first"),
            },
            &catalog,
        );

        assert_eq!(tree.phase(node), Some(&Phase::Running));
        assert_eq!(launched(&effects), vec![node]);
        assert_eq!(
            slots(&tree, node),
            vec![
                ("a".to_string(), Value::String("first".to_string())),
                ("b".to_string(), Value::String("second".to_string())),
            ]
        );
    }

    #[test]
    fn background_calls_finish_the_node_and_wait_for_the_last_one() {
        let catalog = catalog(&[("work", Mode::Background)]);
        let mut tree = Tree::new();
        let node = running(&mut tree);

        let effects = tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: Message::new(
                    Role::Assistant,
                    vec![call("a", "work", "{}"), call("b", "work", "{}")],
                ),
            },
            &catalog,
        );

        assert_eq!(tree.phase(node), Some(&Phase::Done));
        assert!(!launched(&effects).contains(&node));
        let children = tree.node(node).expect("node").children.clone();
        assert!(tree.is_detached(children[0]));
        assert_eq!(slots(&tree, node).len(), 2);
        for child in &children {
            consume_input(&mut tree, *child);
        }

        tree.reduce(
            Event::Completed {
                node: children[0],
                job: job_of(&tree, children[0]),
                result: message("first"),
            },
            &catalog,
        );
        assert_eq!(tree.phase(node), Some(&Phase::Done));
        assert_eq!(tree.node(node).expect("node").pending.len(), 3);

        let effects = tree.reduce(
            Event::Completed {
                node: children[1],
                job: job_of(&tree, children[1]),
                result: message("second"),
            },
            &catalog,
        );

        assert_eq!(tree.phase(node), Some(&Phase::Running));
        assert_eq!(launched(&effects), vec![node]);
        assert_eq!(slots(&tree, node).len(), 2);
        assert_eq!(tree.node(node).expect("node").pending.len(), 4);
    }

    #[test]
    fn a_tool_result_becomes_the_slot_content() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let node = running(&mut tree);
        tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: Message::new(Role::Assistant, vec![call("a", "echo", "{}")]),
            },
            &catalog,
        );
        let child = tree.node(node).expect("node").children[0];
        consume_input(&mut tree, child);

        tree.reduce(
            Event::Completed {
                node: child,
                job: job_of(&tree, child),
                result: Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result(
                        "a",
                        serde_json::json!({ "ok": true }),
                    )],
                ),
            },
            &catalog,
        );

        assert_eq!(
            slots(&tree, node),
            vec![("a".to_string(), serde_json::json!({ "ok": true }))]
        );
    }

    #[test]
    fn mode_in_arguments_selects_a_background_child() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let node = running(&mut tree);

        tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: Message::new(
                    Role::Assistant,
                    vec![call("a", "echo", r#"{"mode":"background"}"#)],
                ),
            },
            &catalog,
        );

        let child = tree.node(node).expect("node").children[0];
        assert!(tree.is_detached(child));
        assert_eq!(tree.node(node).expect("node").pending.len(), 1);
    }

    #[test]
    fn an_unknown_tool_reports_the_error_and_restarts() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let node = running(&mut tree);

        let effects = tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: Message::new(Role::Assistant, vec![call("a", "nope", "{}")]),
            },
            &catalog,
        );

        assert!(tree.node(node).expect("node").children.is_empty());
        assert_eq!(
            slots(&tree, node),
            vec![(
                "a".to_string(),
                Value::String("unknown tool: nope".to_string())
            )]
        );
        assert_eq!(launched(&effects), vec![node]);
    }

    fn two_call_parent(tree: &mut Tree, catalog: &Catalog) -> (NodeId, Vec<NodeId>) {
        let node = running(tree);
        tree.reduce(
            Event::Completed {
                node,
                job: job_of(tree, node),
                result: Message::new(
                    Role::Assistant,
                    vec![call("a", "echo", "{}"), call("b", "echo", "{}")],
                ),
            },
            catalog,
        );
        let children = tree.node(node).expect("node").children.clone();
        for child in &children {
            consume_input(tree, *child);
        }
        (node, children)
    }

    #[test]
    fn a_cancelled_child_settles_its_slot_with_an_error() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let (node, children) = two_call_parent(&mut tree, &catalog);

        tree.reduce(Event::CancelRequest { node: children[0] }, &catalog);
        assert_eq!(tree.phase(children[0]), Some(&Phase::Cancelled));
        assert_eq!(tree.phase(node), Some(&Phase::Awaiting));

        tree.reduce(
            Event::Completed {
                node: children[1],
                job: job_of(&tree, children[1]),
                result: message("second"),
            },
            &catalog,
        );

        let slots = slots(&tree, node);
        assert_eq!(slots.len(), 2);
        assert_eq!(
            slots[1],
            ("b".to_string(), Value::String("second".to_string()))
        );
        assert_eq!(
            slots[0],
            (
                "a".to_string(),
                Value::String("the call did not complete: cancelled".to_string())
            )
        );
        assert_eq!(tree.phase(node), Some(&Phase::Running));
    }

    #[test]
    fn cancelling_the_last_child_restarts_the_parent() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let (node, children) = two_call_parent(&mut tree, &catalog);

        tree.reduce(
            Event::Completed {
                node: children[1],
                job: job_of(&tree, children[1]),
                result: message("second"),
            },
            &catalog,
        );
        let effects = tree.reduce(Event::CancelRequest { node: children[0] }, &catalog);

        assert_eq!(launched(&effects), vec![node]);
        assert_eq!(tree.phase(node), Some(&Phase::Running));
        assert_eq!(slots(&tree, node).len(), 2);
    }

    #[test]
    fn a_cancelled_background_child_lands_as_text() {
        let catalog = catalog(&[("echo", Mode::Background)]);
        let mut tree = Tree::new();
        let node = running(&mut tree);
        tree.reduce(
            Event::Completed {
                node,
                job: job_of(&tree, node),
                result: Message::new(Role::Assistant, vec![call("a", "echo", "{}")]),
            },
            &catalog,
        );
        let child = tree.node(node).expect("node").children[0];
        consume_input(&mut tree, child);
        assert_eq!(tree.phase(node), Some(&Phase::Done));

        let effects = tree.reduce(Event::CancelRequest { node: child }, &catalog);

        assert_eq!(launched(&effects), vec![node]);
        assert_eq!(tree.node(node).expect("node").pending.len(), 2);
        assert!(matches!(
            tree.node(node).expect("node").pending[1],
            Content::Text { .. }
        ));
    }

    #[test]
    fn a_recovered_running_node_without_a_job_turns_aborted() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let node = running(&mut tree);
        tree.set_job(node, None);

        tree.reduce(Event::Recovered { node }, &catalog);

        assert_eq!(tree.phase(node), Some(&Phase::Aborted));
    }

    #[test]
    fn a_recovered_awaiting_node_collects_before_it_runs() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let (node, children) = two_call_parent(&mut tree, &catalog);

        tree.reduce(
            Event::Completed {
                node: children[0],
                job: job_of(&tree, children[0]),
                result: message("first"),
            },
            &catalog,
        );
        tree.set_job(children[1], None);
        tree.set_phase(children[1], Phase::Done);
        tree.set_job(node, None);
        assert_eq!(tree.phase(node), Some(&Phase::Awaiting));

        let effects = tree.reduce(Event::Recovered { node }, &catalog);

        assert_eq!(launched(&effects), vec![node]);
        let slots = slots(&tree, node);
        assert_eq!(
            slots[0],
            ("a".to_string(), Value::String("first".to_string()))
        );
        assert_eq!(
            slots[1],
            (
                "b".to_string(),
                Value::String("the call did not complete: done".to_string())
            )
        );
    }

    #[test]
    fn a_partial_delta_reaches_the_event_stream() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let node = running(&mut tree);
        let job = job_of(&tree, node);
        let delta = vec![crate::block::BlockDelta {
            index: 0,
            content: Content::new_text("hi"),
        }];

        let effects = tree.reduce(
            Event::Partial {
                node,
                job,
                delta: delta.clone(),
            },
            &catalog,
        );

        assert!(matches!(
            effects.as_slice(),
            [Effect::Publish(TreeEvent::Partial { node: published, delta: published_delta })]
                if *published == node && published_delta.len() == delta.len()
        ));
    }

    #[test]
    fn a_failed_round_answers_its_dangling_calls() {
        let catalog = catalog(&[("echo", Mode::Sync)]);
        let mut tree = Tree::new();
        let (node, children) = two_call_parent(&mut tree, &catalog);
        for (child, call_id) in children.iter().zip(["a", "b"]) {
            tree.reduce(
                Event::Completed {
                    node: *child,
                    job: job_of(&tree, *child),
                    result: Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(call_id, serde_json::json!("ok"))],
                    ),
                },
                &catalog,
            );
        }
        let job = tree.job_of(node).expect("job");
        consume_input(&mut tree, node);

        tree.reduce(
            Event::Failed {
                node,
                job: Some(job),
                error: "unknown entry: echo".to_string(),
            },
            &catalog,
        );

        assert_eq!(tree.phase(node), Some(&Phase::Failed));
        let contexts = &tree.node(node).expect("node").contexts;
        assert_eq!(contexts.len(), 2);
        let answers = &contexts[1];
        assert_eq!(answers.role, Role::Tool);
        let settled: Vec<(String, Value)> = answers
            .content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCallRes { call_id, content } => {
                    Some((call_id.clone(), content.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            settled,
            vec![
                (
                    "a".to_string(),
                    serde_json::json!({ "error": "unknown entry: echo" })
                ),
                (
                    "b".to_string(),
                    serde_json::json!({ "error": "unknown entry: echo" })
                ),
            ]
        );
    }

    #[test]
    fn a_failure_without_dangling_calls_keeps_the_history() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let node = running(&mut tree);
        tree.push_context(
            node,
            Message::new(Role::User, vec![Content::new_text("go")]),
        );

        tree.reduce(
            Event::Failed {
                node,
                job: Some(job_of(&tree, node)),
                error: "no chat route found".to_string(),
            },
            &catalog,
        );

        assert_eq!(tree.phase(node), Some(&Phase::Failed));
        assert_eq!(tree.node(node).expect("node").contexts.len(), 1);
    }

    #[test]
    fn a_partial_delta_of_a_stale_job_is_dropped() {
        let catalog = Catalog::new();
        let mut tree = Tree::new();
        let node = running(&mut tree);
        let stale = tree.next_job_id();

        let effects = tree.reduce(
            Event::Partial {
                node,
                job: stale,
                delta: Vec::new(),
            },
            &catalog,
        );

        assert!(effects.is_empty());
    }
}
