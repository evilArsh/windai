use agent::context::{Context, Contexts, Kind, StopReason};
use agent::handler::{Agent, AgentOptions};
use agent::log::Log;
use agent::router::Router;
use agent::tree::event::{Effect, Event};
use agent::tree::{ModelRun, Plan, Spawn, Step, ToolCall};
use agent::tree::{NodeId, Phase, Tree};
use ai::{Content, Message, Role};
use serde_json::{Value, json};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

/// 记录写入内容, 并按需失败
#[derive(Clone, Default)]
struct Recorder {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    buffer: Vec<u8>,
    count: usize,
    fail_at: Option<usize>,
    fail_from: Option<usize>,
}

impl Recorder {
    fn new() -> Self {
        Self::default()
    }

    /// 只让第 `at` 次写入失败
    fn fail_at(&self, at: usize) {
        self.state.lock().expect("lock the recorder").fail_at = Some(at);
    }

    /// 从第 `at` 次写入开始全部失败
    fn fail_from(&self, at: usize) {
        self.state.lock().expect("lock the recorder").fail_from = Some(at);
    }

    fn lines(&self) -> Vec<Context> {
        let state = self.state.lock().expect("lock the recorder");
        String::from_utf8(state.buffer.clone())
            .expect("the recorder holds utf8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("parse the log line"))
            .collect()
    }
}

impl Write for Recorder {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let mut state = self.state.lock().expect("lock the recorder");
        let next = state.count + 1;
        if state.fail_at == Some(next) {
            state.fail_at = None;
            return Err(std::io::Error::other("the session log is full"));
        }
        if state.fail_from.is_some_and(|at| next >= at) {
            return Err(std::io::Error::other("the session log is full"));
        }
        state.count = next;
        state.buffer.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn tree_with(recorder: &Recorder) -> (Tree, broadcast::Receiver<Context>) {
    let (events, receiver) = broadcast::channel(256);
    let log = Log::with_writer(Box::new(recorder.clone()));
    (Tree::with_log(log, events), receiver)
}

fn open(path: &std::path::Path) -> Tree {
    Tree::open(path, broadcast::channel(16).0)
}

fn user(text: &str) -> Message {
    Message::new(Role::User, vec![Content::new_text(text)])
}

fn assistant(text: &str) -> Message {
    Message::new(Role::Assistant, vec![Content::new_text(text)])
}

fn calls(ids: &[&str]) -> Message {
    Message::new(
        Role::Assistant,
        ids.iter()
            .map(|id| Content::new_tool_req(*id, "tool", None::<String>))
            .collect(),
    )
}

fn tool_result(call_id: &str, content: &str) -> Message {
    Message::new(
        Role::Tool,
        vec![Content::new_tool_result(
            call_id,
            Value::String(content.into()),
        )],
    )
}

fn plan(ids: &[&str]) -> Plan {
    Plan {
        steps: ids
            .iter()
            .map(|id| {
                Step::Spawn(Spawn::ToolCall(ToolCall {
                    tool: "tool".into(),
                    call_id: (*id).into(),
                    call_params: Some(json!({})),
                    fork: true,
                    detached: false,
                    suspended: false,
                }))
            })
            .collect(),
    }
}

fn model_plan(ids: &[&str]) -> Plan {
    Plan {
        steps: ids
            .iter()
            .map(|id| {
                Step::Spawn(Spawn::ModelRun(ModelRun {
                    tool: "agent_model".into(),
                    call_id: Some((*id).into()),
                    input: vec![Content::new_text("task")],
                    fork: false,
                    detached: false,
                }))
            })
            .collect(),
    }
}

fn spawn(node: NodeId, parent: Option<NodeId>) -> Context {
    Context::spawn(node, parent, None)
}

fn call_spawn(node: NodeId, parent: Option<NodeId>, call_id: &str) -> Context {
    Context::spawn(
        node,
        parent,
        Some(Spawn::ToolCall(ToolCall {
            tool: "tool".into(),
            call_id: call_id.into(),
            call_params: Some(json!({})),
            fork: false,
            detached: false,
            suspended: false,
        })),
    )
}

fn enqueue(tree: &mut Tree, text: &str) -> Vec<agent::tree::event::Effect> {
    tree.reduce(Event::Enqueue {
        node: None,
        input: user(text),
    })
}

fn complete(
    tree: &mut Tree,
    node: NodeId,
    result: Message,
    plan: Option<Plan>,
) -> Vec<agent::tree::event::Effect> {
    let job = tree.node(node).expect("node exists").job().expect("job");
    tree.reduce(Event::Completed {
        node,
        job,
        result,
        plan,
    })
}

fn texts(tree: &Tree, node: NodeId) -> Vec<String> {
    tree.node(node)
        .expect("node exists")
        .contexts()
        .entries()
        .iter()
        .filter_map(Context::message_data)
        .map(|message| message.clone().to_text())
        .collect()
}

#[test]
fn round_trip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("session.jsonl");
    let mut tree = open(&path);
    let effects = enqueue(&mut tree, "hello");
    assert!(matches!(
        effects.as_slice(),
        [agent::tree::event::Effect::Launch { node: 1, .. }]
    ));
    complete(&mut tree, 1, assistant("hi"), None);
    assert!(tree.is_quiescent());

    let restored = open(&path);
    assert_eq!(restored.all_node_ids(), tree.all_node_ids());
    let root = restored.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Done);
    assert_eq!(root.contexts().len(), 2);
    assert_eq!(texts(&restored, 1), vec!["hello", "hi"]);
    assert!(root.job().is_none());
    assert!(root.pending().is_empty());
    assert!(restored.is_quiescent());
}

#[test]
fn restore_backfills_tool_results() {
    let nodes = agent::log::fold(vec![
        spawn(1, None),
        Context::message(1, calls(&["a", "b"])),
    ]);
    let root = nodes.first().expect("root");
    assert_eq!(root.phase(), Phase::Aborted);
    let contents = root.contexts();
    assert_eq!(contents.len(), 2);
    let (message, stop_reason) = contents.last_message().expect("last message");
    assert_eq!(stop_reason, StopReason::Aborted);
    assert_eq!(message.content.len(), 2);
    for content in &message.content {
        assert!(
            matches!(content, Content::ToolCallRes { .. }),
            "the missing results are synthesized"
        );
    }
}

#[test]
fn restore_terminal_phases() {
    let nodes = agent::log::fold(vec![
        spawn(1, None),
        Context::message(1, assistant("done")),
        call_spawn(2, Some(1), "a"),
        Context::message_with(2, assistant("boom"), StopReason::Error),
        call_spawn(3, Some(1), "b"),
        Context::message(3, user("cut")),
    ]);
    let phases: Vec<Phase> = nodes.iter().map(|node| node.phase()).collect();
    assert_eq!(phases, vec![Phase::Done, Phase::Failed, Phase::Aborted]);
}

#[test]
fn restore_marks_nodes_delivered() {
    let nodes = agent::log::fold(vec![
        spawn(1, None),
        Context::message(1, assistant("done")),
        call_spawn(2, Some(1), "a"),
        Context::message_with(2, assistant("boom"), StopReason::Error),
    ]);
    assert!(nodes.iter().all(|node| node.delivered()));
}

#[test]
fn restore_unknown_parent() {
    let nodes = agent::log::fold(vec![spawn(2, Some(9))]);
    assert!(nodes.is_empty());
}

#[test]
fn spawn_written_on_first_round() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    let mut steps = plan(&["a"]);
    steps.steps.iter_mut().for_each(|step| {
        if let Step::Spawn(Spawn::ToolCall(call)) = step {
            call.suspended = true;
        }
    });
    complete(&mut tree, 1, calls(&["a"]), Some(steps));

    let spawns: Vec<Context> = recorder
        .lines()
        .into_iter()
        .filter(|context| matches!(context.data, Kind::Spawn { .. }))
        .collect();
    assert_eq!(spawns.len(), 1, "only the root has run");
    assert_eq!(tree.node(2).expect("child").logged(), None);
}

#[test]
fn approval_starts_a_suspended_call() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    let mut steps = plan(&["a"]);
    if let Step::Spawn(Spawn::ToolCall(call)) = &mut steps.steps[0] {
        call.suspended = true;
    }
    complete(&mut tree, 1, calls(&["a"]), Some(steps));

    let child = tree.node(1).expect("root").children()[0];
    assert_eq!(tree.node(child).expect("child").phase(), Phase::Suspended);
    let effects = tree.reduce(Event::Approve {
        node: child,
        call_id: "a".into(),
    });
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. })),
        "the approved call starts"
    );
    assert_eq!(tree.node(child).expect("child").phase(), Phase::Running);
}

#[test]
fn prompt_to_a_call_node_is_ignored() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    let mut steps = plan(&["a"]);
    if let Step::Spawn(Spawn::ToolCall(call)) = &mut steps.steps[0] {
        call.suspended = true;
    }
    complete(&mut tree, 1, calls(&["a"]), Some(steps));

    let child = tree.node(1).expect("root").children()[0];
    let prompt = Message::new(Role::System, vec![Content::new_text("be careful")]);
    let effects = tree.reduce(Event::AppendPrompt {
        node: Some(child),
        prompt,
    });
    assert!(effects.is_empty(), "the prompt is ignored");
    assert!(tree.node(child).expect("child").pending().is_empty());

    let effects = tree.reduce(Event::Deny {
        node: child,
        call_id: "a".into(),
        reason: "refused".into(),
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { node, .. } if *node == child)),
        "the denied call does not run"
    );
    assert_eq!(tree.node(child).expect("child").phase(), Phase::Failed);
}

#[test]
fn spawn_write_failure_stays_in_memory() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    recorder.fail_from(1);
    enqueue(&mut tree, "hello");
    let root = tree.node(1).expect("root");
    assert_eq!(root.logged(), Some(false));
    assert_eq!(root.phase(), Phase::Running, "the round still starts");
    complete(&mut tree, 1, assistant("hi"), None);
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Done);
    assert_eq!(texts(&tree, 1), vec!["hello", "hi"]);
    assert!(recorder.lines().is_empty(), "nothing reaches the log");
}

#[test]
fn user_write_failure_aborts_the_round() {
    let recorder = Recorder::new();
    let (mut tree, mut events) = tree_with(&recorder);
    recorder.fail_from(2);
    let effects = enqueue(&mut tree, "hello");
    assert!(effects.is_empty(), "the round must not start");
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Failed);
    assert_eq!(root.contexts().len(), 2);
    assert_eq!(
        root.contexts().last_message().expect("last").1,
        StopReason::Error
    );
    assert_eq!(recorder.lines().len(), 1, "only the spawn is written");
    let mut faults = 0;
    while let Ok(context) = events.try_recv() {
        if matches!(context.data, Kind::Fault { .. }) {
            faults += 1;
        }
    }
    assert_eq!(faults, 1, "the frontend is told about the failed write");
}

#[test]
fn user_write_failure_writes_the_synthetic_answer() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    recorder.fail_at(2);
    enqueue(&mut tree, "hello");
    let lines = recorder.lines();
    assert_eq!(lines.len(), 2);
    let spawned = matches!(lines[0].data, Kind::Spawn { .. });
    let synthetic = lines[1].stop_reason() == Some(StopReason::Error);
    assert!(spawned && synthetic);
    assert_eq!(tree.node(1).expect("root").phase(), Phase::Failed);
}

#[test]
fn pending_messages_stay_in_memory_on_failure() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "first");
    enqueue(&mut tree, "second");
    recorder.fail_from(4);
    complete(&mut tree, 1, assistant("hi"), None);
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Failed);
    assert_eq!(
        texts(&tree, 1),
        vec![
            "first",
            "hi",
            "second",
            "the user message was not recorded: internal error: the session log is full"
        ]
    );
    assert_eq!(
        recorder.lines().len(),
        3,
        "the second user message is not written"
    );
}

#[test]
fn tool_request_write_failure_stops_dispatch() {
    let recorder = Recorder::new();
    let (mut tree, mut events) = tree_with(&recorder);
    recorder.fail_from(3);
    enqueue(&mut tree, "hello");
    let effects = complete(&mut tree, 1, calls(&["a", "b"]), Some(plan(&["a", "b"])));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, agent::tree::event::Effect::Launch { .. })),
        "the tools are not dispatched"
    );
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Failed);
    assert!(root.children().is_empty());
    assert_eq!(root.contexts().len(), 4);
    let mut faults = 0;
    while let Ok(context) = events.try_recv() {
        if matches!(context.data, Kind::Fault { .. }) {
            faults += 1;
        }
    }
    assert_eq!(faults, 1);
}

#[test]
fn answer_write_failure_keeps_the_error_in_memory() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    recorder.fail_from(3);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, assistant("hi"), None);
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Failed);
    assert_eq!(root.contexts().len(), 3);
    assert_eq!(
        root.contexts().last_message().expect("last").1,
        StopReason::Error
    );
    assert_eq!(recorder.lines().len(), 2, "the answer is not written");
}

#[test]
fn child_write_failure_resumes_the_parent() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, calls(&["a"]), Some(model_plan(&["a"])));
    let child = tree.node(1).expect("root").children()[0];

    recorder.fail_at(6);
    let effects = complete(&mut tree, child, assistant("done"), None);

    assert_eq!(tree.node(child).expect("child").phase(), Phase::Failed);
    assert_eq!(tree.node(1).expect("root").phase(), Phase::Running);
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { node, .. } if *node == 1)),
        "the parent continuation starts"
    );
}

#[test]
fn runtime_logs_reach_subscribers_only() {
    let recorder = Recorder::new();
    let (mut tree, mut events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    let job = tree.node(1).expect("root").job().expect("job");
    tree.reduce(Event::Delta {
        node: 1,
        job,
        delta: Vec::new(),
    });
    complete(&mut tree, 1, assistant("hi"), None);

    let mut kinds = Vec::new();
    while let Ok(context) = events.try_recv() {
        kinds.push(context.data);
    }
    assert!(kinds.iter().any(|kind| matches!(kind, Kind::Phase { .. })));
    assert!(kinds.iter().any(|kind| matches!(kind, Kind::Delta { .. })));
    let lines = recorder.lines();
    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(Context::persist));
}

#[test]
fn projection_keeps_every_message() {
    let mut contents = Contexts::default();
    contents.push(Context::message(1, user("hello")));
    contents.push(Context::message(1, calls(&["a"])));
    contents.push(Context::message_with(
        1,
        tool_result("a", "done"),
        StopReason::Aborted,
    ));
    contents.push(Context::message_with(
        1,
        assistant("boom"),
        StopReason::Error,
    ));
    contents.push(Context::message(1, tool_result("b", "ok")));

    let messages = contents.render();
    assert_eq!(messages.len(), 5, "the in-memory contexts are complete");
    assert_eq!(messages[0], user("hello"));
    assert_eq!(messages[1], calls(&["a"]));
    assert_eq!(messages[2], tool_result("a", "done"));
    assert_eq!(messages[3], assistant("boom"));
    assert_eq!(messages[4], tool_result("b", "ok"));
}

#[test]
fn user_role_output_completes() {
    // 适配器以 user 角色返回结果, 节点自己的输出仍记为 assistant
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "scan the image");
    complete(&mut tree, 1, user("recognized text"), None);
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Done);
    assert_eq!(root.contexts().last().expect("last").role, Role::Assistant);
    let lines = recorder.lines();
    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(Context::persist));
}

#[test]
fn abort_persists_tool_results() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, calls(&["a", "b"]), Some(plan(&["a", "b"])));
    tree.reduce(Event::Abort { node: 1 });
    assert!(tree.is_quiescent());
    let aborted = recorder
        .lines()
        .into_iter()
        .filter(|context| context.stop_reason() == Some(StopReason::Aborted))
        .count();
    assert!(aborted >= 2, "the aborted results are written");
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Aborted);
}

#[test]
fn pending_messages_merge_into_one_user_message() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "first");
    enqueue(&mut tree, "second");
    enqueue(&mut tree, "third");
    complete(&mut tree, 1, assistant("hi"), None);

    let root = tree.node(1).expect("root");
    let users: Vec<&Message> = root
        .contexts()
        .entries()
        .iter()
        .filter_map(Context::message_data)
        .filter(|message| message.role == Role::User)
        .collect();
    assert_eq!(users.len(), 2, "the queued messages are merged");
    assert_eq!(users[1].content.len(), 2);
    assert_eq!(users[1].clone().to_text(), "second\n\nthird");
    let persisted = recorder
        .lines()
        .into_iter()
        .filter(|context| {
            context
                .message_data()
                .is_some_and(|message| message.role == Role::User)
        })
        .count();
    assert_eq!(persisted, 2, "one user message per round");
}

#[test]
fn fork_restores_the_parent_prefix() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, assistant("hi"), None);

    // 第二轮生成子节点, 锚点是本轮的 user 消息, 只继承它之前的完整历史
    enqueue(&mut tree, "again");
    complete(&mut tree, 1, calls(&["a"]), Some(plan(&["a"])));
    let child = tree.node(1).expect("root").children()[0];
    let live_prefix = tree
        .node(child)
        .expect("child")
        .contexts()
        .entries()
        .iter()
        .map(|context| context.id.clone())
        .collect::<Vec<_>>();
    let root_prefix = tree.node(1).expect("root").contexts().entries()[..2]
        .iter()
        .map(|context| context.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        live_prefix, root_prefix,
        "the live fork inherits the prefix"
    );
    complete(&mut tree, child, tool_result("a", "done"), None);

    let nodes = agent::log::fold(recorder.lines());
    let root = nodes.iter().find(|node| node.id() == 1).expect("root");
    let child = nodes.iter().find(|node| node.id() == child).expect("child");
    let prefix = child.contexts().entries()[..2]
        .iter()
        .map(|context| &context.id)
        .collect::<Vec<_>>();
    let expected = root.contexts().entries()[..2]
        .iter()
        .map(|context| &context.id)
        .collect::<Vec<_>>();
    assert_eq!(prefix, expected, "the fork prefix is restored");
    assert_eq!(
        root.contexts().entries().len(),
        5,
        "the current turn stays in the parent"
    );
}

#[test]
fn fork_target_is_missing() {
    let nodes = agent::log::fold(vec![
        spawn(1, None),
        Context::message(1, user("hi")),
        call_spawn(2, Some(1), "a"),
        Context::fork(2, 1, "missing"),
    ]);
    let child = nodes.iter().find(|node| node.id() == 2).expect("child");
    assert!(
        child.contexts().is_empty(),
        "a fork without its target keeps nothing"
    );
}

#[test]
fn enqueue_does_not_skip_the_pending_calls() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, calls(&["a", "b"]), Some(plan(&["a", "b"])));
    assert_eq!(tree.node(1).expect("root").phase(), Phase::Awaiting);

    let effects = tree.reduce(Event::Enqueue {
        node: Some(1),
        input: user("again"),
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, agent::tree::event::Effect::Launch { .. })),
        "the round waits for the in-flight calls"
    );
    assert_eq!(tree.node(1).expect("root").phase(), Phase::Awaiting);
}

#[test]
fn continuation_runs_the_projection_before_pending() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, calls(&["a"]), Some(plan(&["a"])));
    tree.reduce(Event::Enqueue {
        node: Some(1),
        input: user("queued"),
    });

    let child = tree.node(1).expect("root").children()[0];
    complete(&mut tree, child, tool_result("a", "done"), None);
    let root = tree.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Running, "the continuation starts");
    let rendered = root
        .contexts()
        .render()
        .iter()
        .map(|message| message.clone().to_text())
        .collect::<Vec<_>>();
    assert!(
        !rendered.iter().any(|text| text.contains("queued")),
        "the continuation runs the projection only"
    );

    complete(&mut tree, 1, assistant("done"), None);
    let queued = tree
        .node(1)
        .expect("root")
        .contexts()
        .entries()
        .iter()
        .filter_map(Context::message_data)
        .any(|message| message.clone().to_text().contains("queued"));
    assert!(queued, "the queued message runs after the continuation");
}

#[test]
fn reactivated_child_does_not_deliver_again() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(
        &mut tree,
        1,
        calls(&["a", "b"]),
        Some(model_plan(&["a", "b"])),
    );
    let child = tree.node(1).expect("root").children()[0];

    complete(&mut tree, child, assistant("first result"), None);
    tree.reduce(Event::Enqueue {
        node: Some(child),
        input: user("run again"),
    });
    complete(&mut tree, child, assistant("second result"), None);

    let results = tree
        .node(1)
        .expect("root")
        .contexts()
        .entries()
        .iter()
        .filter_map(Context::message_data)
        .flat_map(|message| &message.content)
        .filter(|content| matches!(content, Content::ToolCallRes { call_id, .. } if call_id == "a"))
        .count();
    assert_eq!(results, 1, "the child delivers once");
    assert_eq!(tree.node(child).expect("child").phase(), Phase::Done);
}

#[test]
fn enqueue_to_a_call_node_is_ignored() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, calls(&["a"]), Some(plan(&["a"])));
    let child = tree.node(1).expect("root").children()[0];
    complete(&mut tree, child, tool_result("a", "done"), None);

    let effects = tree.reduce(Event::Enqueue {
        node: Some(child),
        input: user("again"),
    });
    assert!(effects.is_empty(), "the call node does not run again");
    assert!(tree.node(child).expect("child").pending().is_empty());
    let results = tree
        .node(1)
        .expect("root")
        .contexts()
        .entries()
        .iter()
        .filter_map(Context::message_data)
        .flat_map(|message| &message.content)
        .filter(|content| matches!(content, Content::ToolCallRes { .. }))
        .count();
    assert_eq!(results, 1, "the parent keeps one result per call");
}

#[test]
fn spawn_carries_the_node_input() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    let mut steps = plan(&["a"]);
    steps.steps.push(Step::Spawn(Spawn::ModelRun(ModelRun {
        tool: "agent_model".into(),
        call_id: Some("b".into()),
        input: vec![Content::new_text("scan the image")],
        fork: true,
        detached: false,
    })));
    complete(&mut tree, 1, calls(&["a", "b"]), Some(steps));

    let lines = recorder.lines();
    let call = lines
        .iter()
        .find_map(|context| match &context.data {
            Kind::Spawn {
                data:
                    Some(Spawn::ToolCall(ToolCall {
                        call_id,
                        call_params,
                        ..
                    })),
                ..
            } if call_id == "a" => Some(call_params.clone()),
            _ => None,
        })
        .expect("the call node has a spawn record");
    assert!(
        matches!(call, Some(ref value) if value == &json!({})),
        "the tool input is written"
    );
    let model = lines
        .iter()
        .find_map(|context| match &context.data {
            Kind::Spawn {
                data:
                    Some(Spawn::ModelRun(ModelRun {
                        call_id: Some(call_id),
                        input,
                        ..
                    })),
                ..
            } if call_id == "b" => Some(input.clone()),
            _ => None,
        })
        .expect("the model node has a spawn record");
    assert!(model.is_empty(), "the model content is not a tool input");
    let child = tree.node(2).expect("the call node");
    assert!(child.spawn().is_some_and(Spawn::is_call));
    assert!(
        matches!(
            child.spawn(),
            Some(Spawn::ToolCall(ToolCall {
                call_params: None,
                ..
            }))
        ),
        "the call input is consumed"
    );
    let spawn = child.spawn().expect("the call node has a spawn");
    assert_eq!(spawn.call_id(), Some("a"));
    assert_eq!(spawn.tool(), "tool");
    let model = tree.node(3).expect("the model node");
    assert!(model.spawn().is_some_and(|spawn| !spawn.is_call()));
    assert!(
        matches!(
            model.spawn(),
            Some(Spawn::ModelRun(ModelRun { input, .. })) if input.is_empty()
        ),
        "the model input is consumed"
    );
    assert!(
        model
            .contexts()
            .entries()
            .iter()
            .filter_map(Context::message_data)
            .any(|message| message.role == Role::User && message.clone().to_text().contains("scan"))
    );
}

#[test]
fn detached_child_delivers_a_message() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    let mut steps = plan(&["a"]);
    if let Step::Spawn(Spawn::ToolCall(call)) = &mut steps.steps[0] {
        call.detached = true;
    }
    complete(&mut tree, 1, calls(&["a"]), Some(steps));
    let child = tree.node(1).expect("root").children()[0];
    assert!(
        tree.node(child)
            .expect("child")
            .spawn()
            .is_some_and(Spawn::is_detached)
    );
    complete(&mut tree, child, assistant("background done"), None);
    let queued = tree
        .node(1)
        .expect("root")
        .pending()
        .iter()
        .filter_map(Context::message_data)
        .any(|message| {
            message.role.is_user() && message.clone().to_text().contains("background done")
        });
    assert!(queued, "a background node queues a user message");

    complete(&mut tree, 1, assistant("done"), None);
    let consumed = tree
        .node(1)
        .expect("root")
        .contexts()
        .entries()
        .iter()
        .filter_map(Context::message_data)
        .any(|message| {
            message.role.is_user() && message.clone().to_text().contains("background done")
        });
    assert!(consumed, "the next round consumes the queued message");

    let nodes = agent::log::fold(recorder.lines());
    let restored = nodes
        .iter()
        .find(|node| node.id() == child)
        .expect("the child is restored");
    assert!(
        restored.spawn().is_some_and(Spawn::is_detached),
        "detached survives the restart"
    );
}

#[test]
fn delivery_writes_the_parent() {
    let recorder = Recorder::new();
    let (mut tree, _events) = tree_with(&recorder);
    enqueue(&mut tree, "hello");
    complete(&mut tree, 1, calls(&["a", "b"]), Some(plan(&["a", "b"])));
    let child = tree.node(1).expect("root").children()[0];
    complete(&mut tree, child, tool_result("a", "done"), None);

    assert_eq!(tree.node(1).expect("root").phase(), Phase::Awaiting);
    let delivered = tree
        .node(1)
        .expect("root")
        .contexts()
        .entries()
        .iter()
        .filter_map(Context::message_data)
        .flat_map(|message| &message.content)
        .any(|content| matches!(content, Content::ToolCallRes { call_id, .. } if call_id == "a"));
    assert!(delivered, "the result is pushed into the parent");
    let written = recorder.lines().iter().any(|context| {
        context.node == 1
            && context.message_data().is_some_and(|message| {
                message.content.iter().any(
                |content| matches!(content, Content::ToolCallRes { call_id, .. } if call_id == "a"),
            )
            })
    });
    assert!(written, "the delivered result reaches the log");
}

#[tokio::test]
async fn handler_round_trip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("session.jsonl");
    let handle = Agent::start(AgentOptions {
        cancel: CancellationToken::new(),
        router: Router::new(),
        session: path.clone(),
    });
    let mut events = handle.subscribe();
    handle
        .enqueue(None, user("hello"))
        .await
        .expect("enqueue the task");
    loop {
        let context = events.recv().await.expect("receive a log entry");
        if let Kind::Phase { to } = &context.data
            && to.is_terminal()
            && context.node == 1
        {
            break;
        }
    }
    handle.shutdown();

    let restored = open(&path);
    let root = restored.node(1).expect("root");
    assert_eq!(root.phase(), Phase::Failed);
    assert_eq!(root.contexts().len(), 2);
    assert!(restored.is_quiescent());
}
