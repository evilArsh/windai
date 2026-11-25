use super::{
    JobId, NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
    has_tool_calls,
};
use crate::{
    router::Router,
    tool::{self, Mode, ROUTE_MCP_CALL, ROUTE_TOOL_CALL, Source},
};
use serde_json::{Value, json};
use wind_ai::{Content, Message, Role};

impl Tree {
    pub fn reduce(&mut self, event: Event, router: &Router) -> Vec<Effect> {
        if matches!(event, Event::Partial { .. }) {
            return self.reduce_inner(event, router);
        }
        let before = self.is_quiescent();
        let mut effects = self.reduce_inner(event, router);
        if !before
            && self.is_quiescent()
            && let Some(root) = self.root()
        {
            effects.push(Effect::Publish(TreeEvent::Sealed { root }));
        }
        effects
    }

    fn reduce_inner(&mut self, event: Event, router: &Router) -> Vec<Effect> {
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
                if !current.phase.is_terminal() {
                    return effects;
                }
                effects.extend(self.resume(node));
                effects
            }

            Event::Resume { node } => {
                if let Some(current) = self.node_mut(node)
                    && current.phase.is_suspended()
                {
                    current.phase = if current.task_pending.iter().any(has_tool_calls)
                        && !matches!(
                            current.route.as_deref(),
                            Some(ROUTE_TOOL_CALL | ROUTE_MCP_CALL)
                        ) {
                        Phase::Awaiting
                    } else {
                        Phase::Done
                    };
                }
                self.resume(node)
            }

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

            Event::Suspended { node, job } => {
                if !self.accepts_job(node, job) {
                    return Vec::new();
                }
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

            Event::Completed { node, job, result } => {
                if !self.accepts_job(node, job) {
                    return vec![];
                }
                self.completed(node, result, router, Phase::Done, None)
            }

            Event::Failed { node, job, error } => {
                if job.is_some_and(|job| !self.accepts_job(node, job)) {
                    return vec![];
                }
                let phase = Phase::Failed;
                let Some(current) = self.node(node) else {
                    return vec![];
                };
                if !current.phase.is_running() {
                    return Vec::new();
                }
                let result = match &current.task_id {
                    Some(task_id) => Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(
                            task_id,
                            Value::String(error.clone()),
                        )],
                    ),
                    None => Message::new(Role::Assistant, vec![Content::new_text(error.clone())]),
                };
                self.completed(node, result, router, phase, Some(error))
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
                if current.job.is_some() || current.phase.is_suspended() {
                    return Vec::new();
                }
                if current.phase.is_running() {
                    if current.task_pending.is_empty() {
                        return self.reduce_inner(
                            Event::Failed {
                                node,
                                job: None,
                                error: "recovered job input is missing".into(),
                            },
                            router,
                        );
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
            .is_some_and(|node| node.phase.is_running() && node.job == Some(job))
    }

    fn completed(
        &mut self,
        node: NodeId,
        result: Message,
        router: &Router,
        final_phase: Phase,
        error: Option<String>,
    ) -> Vec<Effect> {
        // 返回 toolcall 表示节点运行未结束,需要继续执行工具调用
        if final_phase.is_done() && has_tool_calls(&result) {
            let calls: Vec<(String, String, Option<String>)> = tool_calls_of(&result)
                .into_iter()
                .map(|(call_id, call_name, arguments)| {
                    (
                        call_id.to_owned(),
                        call_name.to_owned(),
                        arguments.map(str::to_owned),
                    )
                })
                .collect();
            let Some(current) = self.node_mut(node) else {
                return Vec::new();
            };
            current.contexts.append(&mut current.task_pending);
            current.task_pending.push(result);
            current.set_job(None);
            current.set_phase(Phase::Awaiting);
            current.error = None;
            let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged {
                node,
                to: Phase::Awaiting,
                error: None,
            })];
            for (call_id, call_name, arguments) in calls {
                effects.extend(self.dispatch_tool_call(
                    node,
                    &call_id,
                    &call_name,
                    arguments.as_deref(),
                    router,
                ));
            }
            effects.extend(self.resume(node));
            return effects;
        }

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

    fn dispatch_tool_call(
        &mut self,
        node: NodeId,
        call_id: &str,
        call_name: &str,
        arguments: Option<&str>,
        router: &Router,
    ) -> Vec<Effect> {
        let Some(source) = router.source(call_name) else {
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
        let fork = args.fork.unwrap_or(false);
        let (route, input) = match source {
            Source::Route => {
                let contents = match serde_json::from_value::<Vec<Content>>(
                    args.params.unwrap_or(Value::Null),
                ) {
                    Ok(contents) => contents,
                    Err(error) => {
                        self.push_pending_call_res(
                            node,
                            call_id,
                            Value::String(format!("invalid route params: {error}")),
                        );
                        return Vec::new();
                    }
                };
                let mut input = Vec::new();
                let mut texts = Vec::new();
                let mut text_index = None;
                for content in contents {
                    match content {
                        Content::Image { .. } | Content::File { .. } | Content::Audio { .. } => {
                            input.push(content);
                        }
                        other => {
                            text_index.get_or_insert(input.len());
                            texts.push(other.to_string());
                        }
                    }
                }
                if let Some(index) = text_index {
                    input.insert(index, Content::new_text(texts.join("\n\n")));
                }
                (call_name.to_owned(), input)
            }
            Source::ToolCall => (
                tool::ROUTE_TOOL_CALL.to_string(),
                vec![Content::ToolCallReq {
                    call_id: call_id.to_string(),
                    call_name: call_name.to_string(),
                    call_arguments: args.params.map(|p| p.to_string()),
                }],
            ),
            Source::McpCall => (
                tool::ROUTE_MCP_CALL.to_string(),
                vec![Content::ToolCallReq {
                    call_id: call_id.to_string(),
                    call_name: call_name.to_string(),
                    call_arguments: args.params.map(|p| p.to_string()),
                }],
            ),
        };

        self.spawn(
            node,
            route,
            call_id.to_string(),
            input,
            fork,
            mode.is_background(),
        )
    }

    fn spawn(
        &mut self,
        parent: NodeId,
        route: String,
        task_id: String,
        input: Vec<Content>,
        fork: bool,
        detached: bool,
    ) -> Vec<Effect> {
        log::debug!(
            "[Tree] start a new task\nparent: {}\nroute: {:?}\ntask_id: {:?}\ninput_len: {}\nis_background: {}\nfork: {}",
            parent,
            route,
            task_id,
            input.len(),
            detached,
            fork
        );
        if detached {
            self.push_pending_call_res(parent, &task_id, running_marker(parent, &task_id));
        }
        let Some(child) = self.insert_node(
            Some(parent),
            Phase::Running,
            Some(task_id),
            Some(route),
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
        effects.extend(self.start_round(child));
        effects
    }

    fn push_pending_call_res(&mut self, node: NodeId, call_id: &str, content: Value) {
        let Some(current) = self.node_mut(node) else {
            return;
        };
        current.task_pending.push(Message::new(
            Role::Tool,
            vec![Content::new_tool_result(call_id, content)],
        ));
    }

    fn resume(&mut self, node: NodeId) -> Vec<Effect> {
        let Some(current) = self.node(node) else {
            return Vec::new();
        };
        if current.phase.is_suspended() {
            return Vec::new();
        }
        let mut effects = self.collect_results(node);
        let Some(current) = self.node(node) else {
            return effects;
        };
        if current.phase.is_running() || current.result.is_some() {
            return effects;
        }
        if current.phase.is_awaiting() {
            let ready = current
                .task_pending
                .iter()
                .flat_map(tool_calls_of)
                .all(|(id, _, _)| {
                    current.task_pending.iter().flat_map(|message| &message.content).any(|content| {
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
        let children = current.children.clone();
        let mut effects = Vec::new();
        for child in children {
            let Some(current) = self.node(child) else {
                continue;
            };
            if current.delivered || !current.phase.is_terminal() || current.result.is_none() {
                continue;
            }
            let detached = current.detached;
            let matches_call = self.node(parent).is_some_and(|parent| {
                parent.phase.is_awaiting()
                    && parent
                        .task_pending
                        .iter()
                        .flat_map(tool_calls_of)
                        .any(|(id, _, _)| current.task_id.as_deref() == Some(id))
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
                    parent.task_pending.push(result);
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
        if current.result.is_some() || current.job.is_some() {
            return Vec::new();
        }
        if current.task_pending.is_empty() {
            current.task_pending = current.take_pending();
        }
        if current.task_pending.is_empty() {
            return Vec::new();
        }
        let job = self.next_job_id();
        if let Some(current) = self.node_mut(node) {
            current.set_job(Some(job));
            current.set_phase(Phase::Running);
            current.error = None;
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
        if current.phase.is_terminal() {
            return Vec::new();
        }
        let children = current.children.clone();
        for child in children {
            let Some(current) = self.node_mut(child) else {
                continue;
            };
            if !current.phase.is_terminal() {
                continue;
            }
            let detached = current.detached;
            if let Some(result) = current.take_result()
                && let Some(parent) = self.node_mut(node)
            {
                if detached {
                    parent.push_pending(result.to_text_content(Role::User));
                } else {
                    parent.task_pending.push(result);
                }
            }
        }
        let Some(current) = self.node_mut(node) else {
            return Vec::new();
        };
        let tool_task = matches!(
            current.route.as_deref(),
            Some(ROUTE_TOOL_CALL | ROUTE_MCP_CALL)
        );
        if !tool_task {
            let call_ids: Vec<String> = current
                .task_pending
                .iter()
                .flat_map(tool_calls_of)
                .map(|(id, _, _)| id.to_string())
                .collect();
            for id in call_ids {
                let answered = current.task_pending.iter().flat_map(|message| &message.content)
                    .any(|content| matches!(content, Content::ToolCallRes { call_id, .. } if call_id == &id));
                if !answered {
                    current.task_pending.push(Message::new(
                        Role::Tool,
                        vec![Content::new_tool_result(id, json!("aborted"))],
                    ));
                }
            }
        }
        let output = if tool_task && let Some(task_id) = &current.task_id {
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result(task_id, json!("aborted"))],
            )
        } else {
            Message::new(Role::Assistant, vec![Content::new_text("aborted")])
        };
        let job = current.job;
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
            .filter(|node| !node.delivered)
            .and_then(|node| node.parent)
        else {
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

fn running_marker(node_id: NodeId, call_id: &str) -> Value {
    json!({ "status": format!("the task node is running in the background. node_id: {node_id}, task_id: {call_id}") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;
    use crate::router::Route;
    use crate::tool::{BuiltinCaller, McpCaller, Spec};
    use std::sync::Arc;
    use wind_ai::{AdapterType, Model};

    struct Echo;

    #[async_trait::async_trait]
    impl BuiltinCaller for Echo {
        fn name(&self) -> &str {
            "tool"
        }

        fn description(&self) -> &str {
            "echo the arguments"
        }

        fn parameters(&self) -> Option<Value> {
            None
        }

        async fn call(&self, arguments: Value) -> Result<Value> {
            Ok(arguments)
        }
    }

    #[async_trait::async_trait]
    impl McpCaller for Echo {
        async fn call(&self, _name: &str, arguments: Value) -> Result<Value> {
            Ok(arguments)
        }

        async fn list_tools(&self) -> Vec<Spec> {
            vec![mcp_spec("tool")]
        }
    }

    fn mcp_spec(name: &str) -> Spec {
        Spec {
            name: name.into(),
            description: "echo the arguments".into(),
            parameters: None,
            source: Source::McpCall,
        }
    }

    fn text(value: &str) -> Message {
        Message::new(Role::User, vec![Content::new_text(value)])
    }

    fn answer(value: &str) -> Message {
        Message::new(Role::Assistant, vec![Content::new_text(value)])
    }

    fn call(id: &str) -> Message {
        Message::new(
            Role::Assistant,
            vec![Content::ToolCallReq {
                call_id: id.into(),
                call_name: "tool".into(),
                call_arguments: Some("{\"params\":42}".into()),
            }],
        )
    }

    fn catalog() -> Router {
        let mut router = Router::new();
        router.register_builtin(Arc::new(Echo));
        router
    }

    fn remote_catalog() -> Router {
        let mut router = Router::new();
        router.register_mcp(Arc::new(Echo));
        router
    }

    fn route_catalog() -> Router {
        let mut router = Router::new();
        router.register_route(vec![Route {
            name: "route".into(),
            model: Model::new(
                "route",
                AdapterType::OpenAICompletion,
                "http://localhost",
                "",
            ),
            description: "route capability".into(),
            mode: false,
            fork: false,
        }]);
        router
    }

    #[test]
    fn route_input_preserves_media_and_merges_text_and_whole_structured_blocks() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let arguments = json!({"params": [
            {"kind": "text", "content": "first"},
            {"kind": "image", "content": "QUJD"},
            {"kind": "reasoning", "content": "thinking", "signature": "sig"},
            {"kind": "file", "source": "/scan.pdf"},
            {"kind": "tool_call_req", "call_id": "nested", "call_name": "tool", "call_arguments": "{}"},
            {"kind": "audio", "content": "AA==", "format": "wav"},
            {"kind": "tool_call_res", "call_id": "nested", "content": {"ok": true}},
            {"kind": "text", "content": "last"}
        ]}).to_string();
        tree.dispatch_tool_call(root, "call", "route", Some(&arguments), &route_catalog());
        let child = tree.node(tree.node(root).unwrap().children[0]).unwrap();
        let input = &child.task_pending[0].content;
        assert_eq!(input.len(), 4);
        let texts: Vec<_> = input
            .iter()
            .filter_map(|item| match item {
                Content::Text { content } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            vec![concat!(
                "first\n\n",
                "{\"kind\":\"reasoning\",\"content\":\"thinking\",\"signature\":\"sig\"}\n\n",
                "{\"kind\":\"tool_call_req\",\"call_id\":\"nested\",\"call_name\":\"tool\",\"call_arguments\":\"{}\"}\n\n",
                "{\"kind\":\"tool_call_res\",\"call_id\":\"nested\",\"content\":{\"ok\":true}}\n\nlast"
            )]
        );
        let media: Vec<_> = input
            .iter()
            .filter(|item| !matches!(item, Content::Text { .. }))
            .cloned()
            .collect();
        let expected = vec![
            Content::new_image("QUJD"),
            Content::new_file_source("/scan.pdf"),
            Content::new_audio("AA==", "wav"),
        ];
        assert_eq!(
            serde_json::to_value(media).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }

    #[tokio::test]
    async fn tool_and_mcp_params_keep_their_json_shape() {
        let mut builtin = Router::new();
        builtin.register_builtin(Arc::new(Echo));
        let remote = remote_catalog();
        for (catalog, mcp) in [(&builtin, false), (&remote, true)] {
            for params in [
                json!(42),
                json!({"file": "scan.pdf"}),
                json!([1, 2]),
                Value::Null,
            ] {
                let mut tree = Tree::new();
                enqueue(&mut tree, None, text("question"));
                let root = tree.root().unwrap();
                let args = json!({"params": params}).to_string();
                tree.dispatch_tool_call(root, "call", "tool", Some(&args), catalog);
                let child = tree.node(tree.node(root).unwrap().children[0]).unwrap();
                assert_eq!(
                    child.route.as_deref(),
                    Some(if mcp {
                        tool::ROUTE_MCP_CALL
                    } else {
                        tool::ROUTE_TOOL_CALL
                    })
                );
                let Content::ToolCallReq { call_arguments, .. } = &child.task_pending[0].content[0]
                else {
                    panic!("expected a tool call");
                };
                let actual = call_arguments
                    .as_deref()
                    .map(|args| serde_json::from_str::<Value>(args).unwrap())
                    .unwrap_or(Value::Null);
                assert_eq!(actual, params);
            }
        }
    }

    #[test]
    fn invalid_route_params_return_a_tool_error_without_spawning() {
        for arguments in [
            "{}",
            r#"{"params":null}"#,
            r#"{"params":42}"#,
            r#"{"params":"text"}"#,
            r#"{"params":[{"kind":"unknown"}]}"#,
            r#"{"params":[{"kind":"text"}]}"#,
        ] {
            let mut tree = Tree::new();
            enqueue(&mut tree, None, text("question"));
            let root = tree.root().unwrap();
            let effects =
                tree.dispatch_tool_call(root, "call", "route", Some(arguments), &route_catalog());
            assert!(effects.is_empty(), "{arguments}");
            let parent = tree.node(root).unwrap();
            assert!(parent.children.is_empty());
            assert!(
                matches!(parent.task_pending.last().unwrap().content.as_slice(),
                [Content::ToolCallRes { call_id, content: Value::String(error) }] if call_id == "call" && error.contains("params"))
            );
        }
    }

    #[test]
    fn fork_copies_parent_contexts_and_a_plain_spawn_starts_empty() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        finish(&mut tree, root, answer("history"));
        let history = tree.node(root).unwrap().contexts.clone();
        assert_eq!(history.len(), 2);
        let params = json!([{"kind": "text", "content": "work"}]);

        let forked = json!({"params": params, "fork": true}).to_string();
        tree.dispatch_tool_call(root, "forked", "route", Some(&forked), &route_catalog());
        let plain = json!({"params": params}).to_string();
        tree.dispatch_tool_call(root, "plain", "route", Some(&plain), &route_catalog());

        let children = &tree.node(root).unwrap().children;
        assert_eq!(tree.node(children[0]).unwrap().contexts, history);
        assert!(tree.node(children[1]).unwrap().contexts.is_empty());
    }

    fn enqueue(tree: &mut Tree, node: Option<NodeId>, input: Message) {
        tree.reduce(Event::Enqueue { node, input }, &catalog());
    }

    fn finish(tree: &mut Tree, node: NodeId, result: Message) -> Vec<Effect> {
        let job = tree.node(node).unwrap().job.unwrap();
        tree.reduce(Event::Completed { node, job, result }, &catalog())
    }

    #[test]
    fn input_moves_to_task_pending_and_later_input_waits() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("first"));
        let root = tree.root().unwrap();
        assert!(tree.node(root).unwrap().contexts.is_empty());
        assert!(tree.node(root).unwrap().pending.is_empty());
        assert_eq!(tree.node(root).unwrap().task_pending, vec![text("first")]);
        enqueue(&mut tree, Some(root), text("later"));
        assert_eq!(tree.node(root).unwrap().pending, vec![text("later")]);
        finish(&mut tree, root, answer("first answer"));
        let node = tree.node(root).unwrap();
        assert_eq!(node.contexts, vec![text("first"), answer("first answer")]);
        assert_eq!(node.task_pending, vec![text("later")]);
        assert!(node.result.is_none());
        assert!(node.delivered);
        finish(&mut tree, root, answer("second answer"));
        assert_eq!(tree.node(root).unwrap().phase, Phase::Done);
        assert!(tree.node(root).unwrap().task_pending.is_empty());
    }

    #[test]
    fn tool_chain_excludes_pending_and_delivered_children_do_not_block() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        finish(&mut tree, root, call("first"));
        let child = tree.node(root).unwrap().children[0];
        assert_eq!(tree.node(root).unwrap().contexts, vec![text("question")]);
        assert_eq!(tree.node(root).unwrap().task_pending, vec![call("first")]);
        enqueue(&mut tree, Some(root), text("later"));
        enqueue(&mut tree, Some(child), text("child later"));
        let response = Message::new(
            Role::Tool,
            vec![Content::new_tool_result("first", json!(42))],
        );
        finish(&mut tree, child, response.clone());
        assert!(tree.node(child).unwrap().delivered);
        assert!(tree.node(child).unwrap().result.is_none());
        assert_eq!(tree.node(child).unwrap().phase, Phase::Running);
        assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
        assert_eq!(
            tree.node(root).unwrap().task_pending,
            vec![call("first"), response]
        );
        assert_eq!(tree.node(root).unwrap().pending, vec![text("later")]);
        finish(&mut tree, root, call("second"));
        let second = tree.node(root).unwrap().children[1];
        finish(
            &mut tree,
            second,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("second", json!(43))],
            ),
        );
        assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
        finish(&mut tree, child, answer("private"));
        assert!(tree.node(child).unwrap().result.is_none());
        assert_eq!(tree.node(root).unwrap().pending, vec![text("later")]);
        finish(&mut tree, root, answer("final"));
        assert_eq!(tree.node(root).unwrap().task_pending, vec![text("later")]);
    }

    #[test]
    fn a_reasoning_part_does_not_hide_the_tool_calls() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let mut mixed = call("first");
        mixed.content.insert(
            0,
            Content::Reasoning {
                content: "think".to_string(),
                signature: None,
            },
        );
        finish(&mut tree, root, mixed);
        let node = tree.node(root).unwrap();
        assert_eq!(node.phase, Phase::Awaiting);
        assert_eq!(node.children.len(), 1);
    }

    #[test]
    fn unclaimed_result_blocks_new_work_until_parent_takes_it() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Suspended, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent)
            .unwrap()
            .task_pending
            .push(call("call"));
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("call".into()),
                Some("ocr".into()),
                None,
                false,
                false,
            )
            .unwrap();
        enqueue(&mut tree, Some(child), text("work"));
        enqueue(&mut tree, Some(child), text("later"));
        finish(&mut tree, child, answer("value"));
        let node = tree.node(child).unwrap();
        assert_eq!(node.phase, Phase::Done);
        assert!(!node.delivered);
        assert_eq!(node.pending, vec![text("later")]);
        assert!(
            matches!(node.result.as_ref().unwrap().content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "call")
        );
        enqueue(&mut tree, Some(child), text("more"));
        assert_eq!(tree.node(child).unwrap().phase, Phase::Done);
        tree.reduce(Event::Resume { node: parent }, &catalog());
        assert!(tree.node(child).unwrap().delivered);
        assert_eq!(tree.node(child).unwrap().phase, Phase::Running);
        assert!(tree.node(child).unwrap().result.is_none());
        finish(&mut tree, child, answer("private"));
        assert!(tree.node(child).unwrap().result.is_none());
        assert_eq!(
            tree.node(child).unwrap().contexts.last(),
            Some(&answer("private"))
        );
    }

    #[test]
    fn background_result_enters_pending_once_without_touching_active_job() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let mut request = call("background");
        if let Content::ToolCallReq { call_arguments, .. } = &mut request.content[0] {
            *call_arguments = Some("{\"mode\":\"background\",\"params\":42}".into());
        }
        finish(&mut tree, root, request);
        let child = tree.node(root).unwrap().children[0];
        assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
        let active = tree.node(root).unwrap().task_pending.clone();
        assert!(
            matches!(active[0].content.as_slice(), [Content::ToolCallReq { call_id, .. }] if call_id == "background")
        );
        assert!(
            matches!(active[1].content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "background")
        );
        enqueue(&mut tree, Some(child), text("more"));
        finish(
            &mut tree,
            child,
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("background", json!(42))],
            ),
        );
        assert_eq!(tree.node(root).unwrap().task_pending, active);
        assert_eq!(tree.node(root).unwrap().pending.len(), 1);
        assert_eq!(tree.node(root).unwrap().pending[0].role, Role::User);
        assert!(matches!(
            tree.node(root).unwrap().pending[0].content.as_slice(),
            [Content::Text { .. }]
        ));
        assert!(tree.node(child).unwrap().delivered);
        finish(&mut tree, child, answer("private"));
        assert_eq!(tree.node(root).unwrap().pending.len(), 1);
    }

    #[test]
    fn recovered_running_task_uses_same_input_and_ignores_old_events() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("work"));
        let root = tree.root().unwrap();
        let old_job = tree.node(root).unwrap().job.unwrap();
        enqueue(&mut tree, Some(root), text("later"));
        let mut restored = Tree::new();
        restored.restore(tree.nodes.into_values().collect());
        restored.reduce(Event::Recovered { node: root }, &catalog());
        let node = restored.node(root).unwrap();
        assert_eq!(node.task_pending, vec![text("work")]);
        assert_eq!(node.pending, vec![text("later")]);
        assert!(node.contexts.is_empty());
        assert!(node.job.unwrap() > old_job);
        assert!(
            restored
                .reduce(Event::Recovered { node: root }, &catalog())
                .is_empty()
        );
        assert!(
            restored
                .reduce(
                    Event::Completed {
                        node: root,
                        job: old_job,
                        result: answer("stale")
                    },
                    &catalog()
                )
                .is_empty()
        );
        finish(&mut restored, root, answer("done"));
        assert_eq!(
            restored.node(root).unwrap().task_pending,
            vec![text("later")]
        );
    }

    #[test]
    fn recovery_reuses_tool_input_and_does_not_spawn_existing_children_again() {
        for route in [ROUTE_TOOL_CALL, ROUTE_MCP_CALL] {
            let mut tree = Tree::new();
            let parent = tree
                .insert_node(None, Phase::Awaiting, None, None, None, false, false)
                .unwrap();
            tree.node_mut(parent).unwrap().task_pending = vec![call("retry")];
            let child = tree
                .insert_node(
                    Some(parent),
                    Phase::Done,
                    Some("retry".into()),
                    Some(route.into()),
                    Some(call("retry").content),
                    false,
                    false,
                )
                .unwrap();
            tree.start_round(child);
            enqueue(&mut tree, Some(child), text("later"));
            let original = tree.node(child).unwrap().task_pending.clone();
            let mut restored = Tree::new();
            restored.restore(tree.nodes.into_values().collect());

            restored.reduce(Event::Recovered { node: parent }, &catalog());
            restored.reduce(Event::Recovered { node: child }, &catalog());

            assert_eq!(restored.nodes().count(), 2);
            assert_eq!(restored.node(parent).unwrap().phase, Phase::Awaiting);
            assert_eq!(restored.node(child).unwrap().task_pending, original);
            assert!(
                matches!(original[0].content.as_slice(), [Content::ToolCallReq { call_id, call_arguments: Some(arguments), .. }] if call_id == "retry" && arguments == "{\"params\":42}")
            );
            finish(
                &mut restored,
                child,
                Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result("retry", json!(42))],
                ),
            );
            assert!(restored.node(child).unwrap().delivered);
            assert_eq!(
                restored.node(child).unwrap().task_pending,
                vec![text("later")]
            );
            assert_eq!(restored.node(parent).unwrap().phase, Phase::Running);
            assert_eq!(restored.node(parent).unwrap().task_pending.len(), 2);
        }
    }

    #[test]
    fn recovery_delivers_saved_result_before_restarting_child() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Awaiting, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent).unwrap().task_pending = vec![call("saved")];
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("saved".into()),
                None,
                Some(vec![Content::new_text("later")]),
                false,
                false,
            )
            .unwrap();
        tree.node_mut(child).unwrap().result = Some(Message::new(
            Role::Tool,
            vec![Content::new_tool_result("saved", json!(42))],
        ));
        let mut restored = Tree::new();
        restored.restore(tree.nodes.into_values().collect());
        let parent_effects = restored.reduce(Event::Recovered { node: parent }, &catalog());
        let child_effects = restored.reduce(Event::Recovered { node: child }, &catalog());
        assert_eq!(
            parent_effects
                .iter()
                .filter(|effect| matches!(effect, Effect::Launch { .. }))
                .count(),
            2
        );
        assert!(child_effects.is_empty());
        assert!(restored.node(child).unwrap().delivered);
        assert!(restored.node(child).unwrap().result.is_none());
        assert_eq!(restored.node(parent).unwrap().task_pending.len(), 2);
    }

    #[test]
    fn recovery_missing_active_input_fails_without_using_queued_work_as_retry() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Suspended, None, None, None, false, false)
            .unwrap();
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Running,
                Some("lost".into()),
                None,
                Some(vec![Content::new_text("later")]),
                false,
                false,
            )
            .unwrap();
        tree.reduce(Event::Recovered { node: child }, &catalog());
        let child = tree.node(child).unwrap();
        assert_eq!(child.phase, Phase::Failed);
        assert!(child.result.is_some());
        assert!(!child.delivered);
        assert_eq!(child.pending, vec![text("later")]);
        assert!(child.task_pending.is_empty());
    }

    #[test]
    fn unknown_tool_and_invalid_arguments_produce_responses_in_current_task() {
        for catalog in [Router::default(), catalog()] {
            let mut tree = Tree::new();
            enqueue(&mut tree, None, text("question"));
            let root = tree.root().unwrap();
            let mut request = call("bad");
            if let Content::ToolCallReq { call_arguments, .. } = &mut request.content[0] {
                *call_arguments = None;
            }
            let job = tree.node(root).unwrap().job.unwrap();
            tree.reduce(
                Event::Completed {
                    node: root,
                    job,
                    result: request.clone(),
                },
                &catalog,
            );
            let root = tree.node(root).unwrap();
            assert_eq!(root.phase, Phase::Running);
            assert_eq!(root.task_pending[0], request);
            assert!(
                matches!(root.task_pending[1].content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "bad")
            );
            assert!(root.pending.is_empty());
        }
    }

    #[test]
    fn abort_commits_active_input_and_never_republishes_a_delivered_result() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Done, None, None, None, false, false)
            .unwrap();
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("once".into()),
                None,
                None,
                false,
                false,
            )
            .unwrap();
        tree.node_mut(child).unwrap().delivered = true;
        enqueue(&mut tree, Some(child), text("active"));
        enqueue(&mut tree, Some(child), text("later"));
        tree.reduce(Event::Abort { node: child }, &catalog());
        let node = tree.node(child).unwrap();
        assert_eq!(node.phase, Phase::Aborted);
        assert_eq!(node.contexts[0], text("active"));
        assert_eq!(node.contexts.len(), 2);
        assert_eq!(node.pending, vec![text("later")]);
        assert!(node.task_pending.is_empty());
        assert!(node.result.is_none());
        assert!(node.delivered);
        assert!(tree.node(parent).unwrap().pending.is_empty());
    }

    #[test]
    fn delivered_child_finishing_again_does_not_resume_its_parent() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Aborted, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent).unwrap().pending = vec![text("waiting for explicit resume")];
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("already delivered".into()),
                None,
                None,
                false,
                false,
            )
            .unwrap();
        tree.node_mut(child).unwrap().delivered = true;
        enqueue(&mut tree, Some(child), text("independent work"));

        let effects = finish(&mut tree, child, answer("private"));

        assert_eq!(tree.node(parent).unwrap().phase, Phase::Aborted);
        assert_eq!(
            tree.node(parent).unwrap().pending,
            vec![text("waiting for explicit resume")]
        );
        assert!(tree.node(child).unwrap().result.is_none());
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Launch { node } if *node == parent))
        );
    }

    #[test]
    fn abort_stops_job_and_keeps_unrelated_pending() {
        let mut tree = Tree::new();
        let root = tree
            .insert_node(None, Phase::Running, None, None, None, false, false)
            .unwrap();
        let input = Message::new(Role::User, vec![Content::new_text("next request")]);
        let notice = Message::new(Role::Assistant, vec![Content::new_text("notice")]);
        let current = tree.node_mut(root).unwrap();
        current.job = Some(1);
        let job = current.job.unwrap();
        current.push_pending(input.clone());
        current.push_pending(notice.clone());
        current.error = Some("previous failure".to_string());

        let effects = tree.abort_node(root);

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Aborted, error: None }),
            Effect::Stop { node, job: stopped },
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
            (None, Some("task"), Role::Tool),
            (Some("ocr"), Some("task"), Role::Tool),
            (Some(ROUTE_TOOL_CALL), Some("task"), Role::Tool),
            (Some(ROUTE_MCP_CALL), Some("task"), Role::Tool),
            (Some(ROUTE_TOOL_CALL), None, Role::Assistant),
            (Some(ROUTE_MCP_CALL), None, Role::Assistant),
        ] {
            let mut tree = Tree::new();
            let root = tree
                .insert_node(None, Phase::Awaiting, None, None, None, false, false)
                .unwrap();
            let child = tree
                .insert_node(
                    Some(root),
                    Phase::Suspended,
                    task_id.map(str::to_string),
                    route.map(str::to_string),
                    None,
                    false,
                    false,
                )
                .unwrap();
            tree.node_mut(child).unwrap().job = None;

            let effects = tree.abort_node(child);

            assert_eq!(effects.len(), 1);
            let current = tree.node(child).unwrap();
            let result = current.result.as_ref().unwrap();
            assert_eq!(result.role, role);
            assert_eq!(current.contexts.len(), 1);
            assert_eq!(
                current.contexts[0].role,
                if matches!(route, Some(ROUTE_TOOL_CALL | ROUTE_MCP_CALL)) && task_id.is_some() {
                    Role::Tool
                } else {
                    Role::Assistant
                }
            );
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
            .insert_node(None, Phase::Awaiting, None, None, None, false, false)
            .unwrap();
        let calls = Message::new(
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
        let done = Message::new(
            Role::Tool,
            vec![Content::new_tool_result("done", json!(42))],
        );
        let input = Message::new(Role::User, vec![Content::new_text("next")]);
        tree.node_mut(root).unwrap().pending = vec![input.clone()];
        tree.node_mut(root).unwrap().task_pending = vec![calls.clone(), done.clone()];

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
            .insert_node(None, Phase::Awaiting, None, None, None, false, false)
            .unwrap();
        let child = tree
            .insert_node(
                Some(root),
                Phase::Done,
                Some("done".to_string()),
                None,
                None,
                false,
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
                false,
                true,
            )
            .unwrap();
        tree.push_pending_call_res(root, "background", running_marker(root, "background"));
        tree.node_mut(root).unwrap().job = Some(1);
        tree.node_mut(background).unwrap().job = Some(2);

        let effects = tree.reduce(Event::Abort { node: root }, &Router::default());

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
                .insert_node(None, phase, None, None, None, false, false)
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

    #[test]
    fn root_finish_publishes_phase_change_then_seal() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let output = answer("final");

        let effects = finish(&mut tree, root, output.clone());

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Done, error: None }),
            Effect::Publish(TreeEvent::Sealed { root: sealed }),
        ] if *changed == root && *sealed == root));
        let node = tree.node(root).unwrap();
        assert_eq!(node.output(), Some(&output));
        assert!(node.result.is_none());
    }

    #[test]
    fn child_finish_keeps_the_raw_output_before_tool_result_wrapping() {
        let mut tree = Tree::new();
        let parent = tree
            .insert_node(None, Phase::Suspended, None, None, None, false, false)
            .unwrap();
        tree.node_mut(parent)
            .unwrap()
            .task_pending
            .push(call("call"));
        let child = tree
            .insert_node(
                Some(parent),
                Phase::Done,
                Some("call".into()),
                None,
                None,
                false,
                false,
            )
            .unwrap();
        enqueue(&mut tree, Some(child), text("work"));
        let output = answer("value");

        let effects = finish(&mut tree, child, output.clone());

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Done, error: None }),
        ] if *changed == child));
        let node = tree.node(child).unwrap();
        assert_eq!(node.output(), Some(&output));
        assert!(
            matches!(node.result.as_ref().unwrap().content.as_slice(), [Content::ToolCallRes { call_id, .. }] if call_id == "call")
        );
    }

    #[test]
    fn failed_completion_keeps_the_error_output() {
        let mut tree = Tree::new();
        enqueue(&mut tree, None, text("question"));
        let root = tree.root().unwrap();
        let job = tree.node(root).unwrap().job.unwrap();

        let effects = tree.reduce(
            Event::Failed {
                node: root,
                job: Some(job),
                error: "boom".into(),
            },
            &catalog(),
        );

        assert!(matches!(effects.as_slice(), [
            Effect::Publish(TreeEvent::PhaseChanged { node: changed, to: Phase::Failed, error: Some(error) }),
            Effect::Publish(TreeEvent::Sealed { root: sealed }),
        ] if *changed == root && *sealed == root && error.as_str() == "boom"));
        let node = tree.node(root).unwrap();
        assert_eq!(node.output(), Some(&answer("boom")));
        assert_eq!(node.error.as_deref(), Some("boom"));
    }
}
