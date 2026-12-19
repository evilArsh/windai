use agent::block::BlockDelta;
use agent::context::{Context, Contexts, Kind, StopReason, TurnId};
use agent::log::{Log, fold};
use agent::router::Router;
use agent::tools::{CallOptions, Mode, ToolId};
use agent::tree::event::{Effect, Event};
use agent::tree::{NodeId, Outcome, Phase, Plan, Spawn, Step, TaskSnapshot, Tree};
use ai::{Content, Message, Role};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::ptr;
use std::sync::Arc;
use tokio::sync::broadcast;

#[test]
fn reader_continues_after_invalid_json_and_utf8() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    writeln!(file, "{{broken").unwrap();
    file.write_all(b"\xff\n").unwrap();
    let user = Context::new(
        1,
        TurnId::generate(),
        Kind::message(text(Role::User, "task")),
    );
    serde_json::to_writer(&mut file, &user).unwrap();
    let records = Log::read(file.path());
    assert_eq!(records.len(), 1);
    assert!(matches!(records[0].data, Kind::Message { .. }));
    assert_eq!(records[0].id, user.id);
}

fn text(role: Role, value: &str) -> Message {
    Message::new(role, vec![Content::new_text(value)])
}

fn tool_requests(call_ids: &[&str]) -> Message {
    Message::new(
        Role::Assistant,
        call_ids
            .iter()
            .map(|&id| Content::new_tool_req(id, "tool", None::<String>))
            .collect(),
    )
}

fn tool_result(call_id: &str, value: impl Into<Value>) -> Message {
    Message::new(
        Role::Tool,
        vec![Content::new_tool_result(call_id, value.into())],
    )
}

struct Session {
    tree: Tree,
    events: broadcast::Receiver<Context>,
    path: tempfile::TempPath,
    log: Log,
}

impl Session {
    fn new() -> Self {
        let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        let (events, receiver) = broadcast::channel(256);
        Self {
            tree: Tree::new(events, Arc::new(Router::new())),
            events: receiver,
            log: Log::open(&path),
            path,
        }
    }

    fn apply(&mut self, event: Event) {
        for effect in self.tree.reduce(event) {
            if let Effect::Record(context) = effect {
                self.log.append(&context).unwrap();
            }
        }
    }

    fn enqueue(&mut self, value: &str) {
        self.apply(Event::Enqueue {
            config: None,
            node: None,
            input: text(Role::User, value),
        });
    }
    fn prompt(&mut self, role: Role, value: &str) {
        self.apply(Event::AppendPrompt {
            node: None,
            prompt: text(role, value),
        });
    }
    fn complete(&mut self, node: NodeId, result: Message, plan: Option<Plan>) {
        let job = self.tree.node(node).unwrap().job().unwrap();
        self.apply(Event::Completed {
            job,
            node,
            result: Kind::message(result),
            plan,
        });
    }
    fn call(&mut self, spawn: Spawn) {
        self.complete(
            1,
            tool_requests(&[spawn.info.call_id().unwrap()]),
            Some(Plan {
                steps: vec![Step::Spawn(spawn)],
            }),
        );
    }
    fn records(&self) -> Vec<Context> {
        Log::read(&self.path)
    }
    fn verify_restore(&self) {
        let records = self.records();
        let mut turns = HashMap::new();
        for entry in &records {
            let owner = (entry.node, entry.by_turn.as_ref());
            let first = turns.entry(&entry.turn_id).or_insert(owner);
            assert_eq!(*first, owner);
            if let Some(parent) = &entry.by_turn {
                assert_eq!(
                    self.tree.node(entry.node).unwrap().parent(),
                    Some(turns[parent].0)
                );
                assert_ne!(parent, &entry.turn_id);
            }
        }
        let restored = Tree::restore(
            fold(records),
            broadcast::channel(2).0,
            Arc::new(Router::new()),
        );
        assert_eq!(restored.all_node_ids(), self.tree.all_node_ids());
        assert!(restored.is_quiescent());
        for live in self.tree.nodes() {
            let node = restored.node(live.id()).unwrap();
            assert_eq!(node.phase(), live.phase());
            assert_eq!(node.outcome(), live.outcome());
            assert_eq!(node.created_at(), live.created_at());
            assert_eq!(node.task_result().output, live.task_result().output);
            assert_eq!(node.turn(), live.turn());
            assert_eq!(node.children(), live.children());
            assert!(node.pending().is_empty() && node.job().is_none());
            let ids = |c: &Contexts| {
                c.entries()
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(ids(node.contexts()), ids(live.contexts()));
            assert_eq!(node.contexts().messages(), live.contexts().messages());
        }
    }
}

fn tool_id() -> ToolId {
    ToolId::new("local", "demo", "test", "tool")
}

fn tool(detached: bool, fork: bool) -> Spawn {
    Spawn::new(
        tool_id(),
        "call",
        json!({}),
        CallOptions {
            mode: if detached {
                Mode::Background
            } else {
                Mode::Sync
            },
            fork,
            ..Default::default()
        },
    )
    .unwrap()
}

fn model_call(id: &str, input: &str, options: CallOptions) -> Spawn {
    Spawn::new(
        ToolId::model("demo", "model"),
        id,
        json!([Content::new_text(input)]),
        options,
    )
    .unwrap()
}

#[test]
fn calls_without_approval_share_metadata_across_the_node_log_and_broadcast() {
    for spawn in [
        tool(false, false),
        model_call("call", "task", Default::default()),
    ] {
        let mut s = Session::new();
        s.enqueue("first");
        let info = Arc::clone(&spawn.info);
        let effects = s.tree.reduce(Event::Completed {
            node: 1,
            job: s.tree.node(1).unwrap().job().unwrap(),
            result: Kind::message(tool_requests(&["call"])),
            plan: Some(Plan {
                steps: vec![Step::Spawn(spawn)],
            }),
        });
        let child = s.tree.node(2).unwrap();
        assert_eq!(child.phase(), Phase::Running);
        assert!(ptr::eq(child.spawn().unwrap(), info.as_ref()));
        let recorded = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Record(Context {
                    data:
                        Kind::Spawn {
                            data: Some(data), ..
                        },
                    ..
                }) => Some(data),
                _ => None,
            })
            .unwrap();
        assert!(Arc::ptr_eq(recorded, &info));
        let mut received = false;
        while let Ok(event) = s.events.try_recv() {
            match event.data {
                Kind::Spawn {
                    data: Some(data), ..
                } => {
                    assert!(Arc::ptr_eq(&data, &info));
                    received = true;
                }
                Kind::Approve { .. } => panic!("unexpected approval"),
                _ => {}
            }
        }
        assert!(received);
    }
}

#[test]
fn only_system_prompts_get_separate_log_entries() {
    let mut s = Session::new();
    s.prompt(Role::User, "prefix");
    s.prompt(Role::System, "system one");
    s.prompt(Role::System, "system two");
    assert!(s.records().is_empty());
    assert!(s.tree.node(1).unwrap().job().is_none());
    s.enqueue("task");
    s.complete(1, text(Role::User, "OCR"), None);
    let root = s.tree.node(1).unwrap();
    assert_eq!(
        root.contexts().messages(),
        [
            text(Role::System, "system one"),
            text(Role::System, "system two"),
            Message::new(
                Role::User,
                vec![Content::new_text("prefix"), Content::new_text("task")]
            ),
            text(Role::Assistant, "OCR")
        ]
    );
    let recorded = std::fs::read_to_string(&s.path).unwrap();
    let kinds: Vec<String> = recorded
        .lines()
        .map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            row["kind"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(kinds, ["spawn", "prompt", "prompt", "message", "message"]);
    s.verify_restore();
}

#[test]
fn tool_continuation_and_fork_survive_restart() {
    let mut s = Session::new();
    s.enqueue("first");
    s.complete(1, text(Role::Assistant, "answer"), None);
    s.enqueue("second");
    let turn = s.tree.node(1).unwrap().turn_id().clone();
    s.call(tool(false, true));
    let child = s.tree.node(2).unwrap();
    assert_eq!(child.contexts().len(), 3);
    s.enqueue("queued");
    s.prompt(Role::System, "later");
    s.complete(2, tool_result("call", json!({"n": 3})), None);
    let root = s.tree.node(1).unwrap();
    assert!(root.pending().is_empty());
    assert_eq!(
        &root.contexts().messages()[4..],
        &[
            tool_result("call", json!({"n": 3})),
            text(Role::System, "later"),
            text(Role::User, "queued"),
        ]
    );
    assert_eq!(root.turn_id(), &turn);
    let child = s.tree.node(2).unwrap();
    let output = child.turn_output().unwrap();
    assert_eq!(output.by_turn.as_ref(), Some(&turn));
    assert_eq!(&output.turn_id, child.turn_id());
    assert_ne!(output.turn_id, turn);
    s.complete(1, text(Role::Assistant, "finished"), None);
    assert!(s.tree.is_quiescent());
    s.verify_restore();
}

#[test]
fn detached_delivery_opens_a_new_task_and_preserves_the_original_tool_turn() {
    let mut s = Session::new();
    s.enqueue("first");
    let original = s.tree.node(1).unwrap().turn_id().clone();
    s.call(tool(true, false));
    s.complete(1, text(Role::Assistant, "background started"), None);
    s.enqueue("second");
    s.enqueue("third");
    s.complete(2, text(Role::Assistant, "result"), None);
    let output = s.tree.node(2).unwrap().contexts().entries().last().unwrap();
    assert_eq!(output.by_turn.as_ref(), Some(&original));
    assert_ne!(output.turn_id, original);
    s.complete(1, text(Role::Assistant, "second done"), None);
    assert_eq!(
        s.tree
            .node(1)
            .unwrap()
            .contexts()
            .last_message()
            .and_then(Context::message_data)
            .unwrap()
            .content,
        [Content::new_text("third"), Content::new_text("result")]
    );
    s.complete(1, text(Role::Assistant, "last"), None);
    s.verify_restore();
}

#[test]
fn a_late_background_result_reopens_the_parent_after_its_sync_call_finishes() {
    let mut s = Session::new();
    s.enqueue("task");
    let original = s.tree.node(1).unwrap().turn_id().clone();
    let background = model_call(
        "background",
        "background work",
        CallOptions {
            mode: Mode::Background,
            ..Default::default()
        },
    );
    s.complete(
        1,
        tool_requests(&["background", "call"]),
        Some(Plan {
            steps: vec![Step::Spawn(background), Step::Spawn(tool(false, false))],
        }),
    );
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.phase(), Phase::Awaiting);
    assert_eq!(root.job(), None);
    assert!(
        matches!(root.contexts().last_message().and_then(Context::message_data).unwrap().content.as_slice(),
        [Content::ToolCallRes { call_id, .. }] if call_id == "background")
    );

    s.complete(3, text(Role::Assistant, "sync done"), None);
    assert_eq!(
        s.tree
            .node(1)
            .unwrap()
            .contexts()
            .last_message()
            .and_then(Context::message_data)
            .unwrap()
            .content,
        [Content::new_tool_result("call", json!("sync done"))]
    );
    s.complete(1, text(Role::Assistant, "sync summarized"), None);
    assert_eq!(s.tree.node(1).unwrap().phase(), Phase::Done);
    assert!(!s.tree.is_quiescent());

    s.complete(2, text(Role::Assistant, "background done"), None);
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.phase(), Phase::Running);
    assert_eq!(
        root.contexts()
            .last_message()
            .and_then(Context::message_data),
        Some(&text(Role::User, "background done"))
    );
    assert_ne!(root.turn_id(), &original);
    assert!(root.by_turn().is_none());
    assert!(!s.tree.is_quiescent());
    s.complete(1, text(Role::Assistant, "final"), None);
    assert!(s.tree.is_quiescent());
    s.verify_restore();
}

#[test]
fn early_background_output_joins_queued_inputs_once_the_sync_call_finishes() {
    let mut s = Session::new();
    s.enqueue("first");
    let original = s.tree.node(1).unwrap().turn_id().clone();
    let background = model_call(
        "background",
        "work",
        CallOptions {
            mode: Mode::Background,
            ..Default::default()
        },
    );
    s.complete(
        1,
        tool_requests(&["background", "call"]),
        Some(Plan {
            steps: vec![Step::Spawn(background), Step::Spawn(tool(false, false))],
        }),
    );
    s.enqueue("second");
    s.complete(2, text(Role::Assistant, "early result"), None);
    assert_eq!(s.tree.node(1).unwrap().phase(), Phase::Awaiting);
    s.complete(3, text(Role::Assistant, "sync result"), None);
    let parent = s.tree.node(1).unwrap();
    assert_eq!(parent.phase(), Phase::Running);
    assert_eq!(parent.turn_id(), &original);
    assert!(parent.pending().is_empty());
    assert_eq!(
        &parent.contexts().messages()[3..],
        &[
            tool_result("call", "sync result"),
            Message::new(
                Role::User,
                vec![
                    Content::new_text("second"),
                    Content::new_text("early result")
                ]
            ),
        ]
    );
    s.complete(1, text(Role::Assistant, "answer"), None);
    s.apply(Event::Enqueue {
        node: Some(2),
        input: text(Role::User, "revisit"),
        config: None,
    });
    s.complete(2, text(Role::Assistant, "not a second delivery"), None);
    assert!(s.tree.is_quiescent());
    s.verify_restore();
}

#[test]
fn a_reopened_model_fork_keeps_its_history_and_delivers_only_once() {
    let mut s = Session::new();
    s.enqueue("previous task");
    s.complete(1, text(Role::Assistant, "previous answer"), None);
    s.enqueue("delegate");
    s.call(model_call(
        "delegated",
        "child task",
        CallOptions {
            fork: true,
            ..Default::default()
        },
    ));

    s.complete(2, text(Role::Assistant, "child answer"), None);
    s.complete(1, text(Role::Assistant, "summary"), None);
    s.tree = Tree::restore(
        fold(s.records()),
        broadcast::channel(16).0,
        Arc::new(Router::new()),
    );
    assert!(s.tree.is_quiescent());
    assert_eq!(
        s.tree.node(2).unwrap().contexts().messages(),
        [
            text(Role::User, "previous task"),
            text(Role::Assistant, "previous answer"),
            text(Role::User, "child task"),
            text(Role::Assistant, "child answer"),
        ]
    );

    s.enqueue("another task");
    s.call(tool(false, false));
    s.apply(Event::Enqueue {
        config: None,
        node: Some(2),
        input: text(Role::User, "revisit"),
    });
    let child = s.tree.node(2).unwrap();
    assert_eq!(child.current_turn().len(), 1);
    assert_eq!(child.by_turn(), None);
    assert!(child.turn_output().is_none());
    assert!(child.current_turn().iter().all(|e| e.by_turn.is_none()));
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.children(), &[2, 3]);
    assert_eq!(s.tree.node(3).unwrap().by_turn(), Some(root.turn_id()));
    let status = serde_json::to_value(root).unwrap();
    assert_eq!(status["children"], json!([2, 3]));
    assert_eq!(status["phase"], "awaiting");
    s.complete(3, text(Role::Assistant, "tool answer"), None);
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.phase(), Phase::Running);
    let history = root.contexts().messages();
    s.complete(2, text(Role::Assistant, "second child answer"), None);
    assert_eq!(s.tree.node(1).unwrap().contexts().messages(), history);
    assert!(!s.tree.is_quiescent());
    s.complete(1, text(Role::Assistant, "finished"), None);
    assert!(s.tree.is_quiescent());
    s.verify_restore();
}

#[test]
fn model_result_uses_the_parent_turn_on_delivery() {
    let mut s = Session::new();
    s.enqueue("parent");
    s.call(model_call(
        "call",
        "child",
        CallOptions {
            fork: false,
            ..Default::default()
        },
    ));

    s.complete(2, text(Role::User, "recognized"), None);
    for node in s.tree.nodes() {
        let entry = node.contexts().entries().last().unwrap();
        assert_eq!(&entry.turn_id, node.turn_id());
        assert_eq!(entry.by_turn.as_ref(), node.by_turn());
    }
    assert_ne!(
        s.tree.node(1).unwrap().turn_id(),
        s.tree.node(2).unwrap().turn_id()
    );
    assert_eq!(
        s.tree
            .node(1)
            .unwrap()
            .contexts()
            .last_message()
            .and_then(Context::message_data)
            .unwrap()
            .content,
        [Content::new_tool_result("call", json!("recognized"))]
    );
    s.complete(1, text(Role::Assistant, "done"), None);
    s.verify_restore();
}

#[test]
fn abort_restores_the_recorded_tool_and_assistant_messages() {
    let mut s = Session::new();
    s.enqueue("task");
    s.call(tool(false, false));
    s.apply(Event::Abort { node: 1 });
    assert!(s.tree.nodes().all(|node| node.phase().is_aborted()));
    assert_eq!(
        s.tree.node(1).unwrap().contexts().messages(),
        [
            text(Role::User, "task"),
            tool_requests(&["call"]),
            tool_result("call", "aborted"),
            text(Role::Assistant, "aborted"),
        ]
    );
    assert_eq!(
        s.records()
            .iter()
            .filter(|entry| entry.stop_reason() == Some(StopReason::Aborted))
            .count(),
        3
    );
    s.verify_restore();
}

fn root_spawn(turn: &TurnId) -> Context {
    Context::new(
        1,
        turn.clone(),
        Kind::Spawn {
            parent: None,
            data: None,
        },
    )
}

#[test]
fn recovery_rejects_unrelated_messages_and_repeated_terminal_outputs() {
    let turn = TurnId::generate();
    let user = Context::new(
        1,
        turn.clone(),
        Kind::message_with(text(Role::User, "task"), StopReason::Aborted),
    );
    let answer = Context::new(
        1,
        turn.clone(),
        Kind::message(text(Role::Assistant, "done")),
    );
    let orphan = Context::new(
        1,
        TurnId::generate(),
        Kind::message_with(text(Role::Assistant, "missing parent"), StopReason::Aborted),
    );
    let late = Context::new(
        1,
        turn.clone(),
        Kind::message_with(text(Role::Assistant, "late"), StopReason::Failed),
    );
    let ids = [user.id.clone(), answer.id.clone()];
    let nodes = fold(vec![root_spawn(&turn), user, orphan, answer, late]);
    let entries = nodes[0].contexts().entries();
    assert_eq!(
        entries.iter().map(|entry| &entry.id).collect::<Vec<_>>(),
        ids.iter().collect::<Vec<_>>()
    );
    assert_eq!(nodes[0].turn_id(), &turn);
    assert_eq!(nodes[0].phase(), Phase::Done);
}

#[test]
fn system_prompts_do_not_start_a_model_turn() {
    let turn = TurnId::generate();
    let system = Context::new(
        1,
        turn.clone(),
        Kind::message(text(Role::System, "system message")),
    );
    let prompt = Context::new(
        1,
        TurnId::generate(),
        Kind::message(text(Role::System, "system prompt")),
    );
    let reply = Context::new(
        1,
        turn.clone(),
        Kind::message(text(Role::Assistant, "orphan")),
    );
    let nodes = fold(vec![root_spawn(&turn), system, prompt, reply]);
    let root = &nodes[0];
    assert_eq!(root.contexts().len(), 2);
    assert!(
        root.contexts()
            .entries()
            .iter()
            .all(|entry| matches!(entry.data, Kind::Prompt { .. }))
    );
    assert!(root.current_turn().is_empty());
    assert_eq!(root.phase(), Phase::Aborted);
}

#[test]
fn a_parent_turn_cannot_authorize_messages_on_another_node() {
    let parent = TurnId::generate();
    let child = TurnId::generate();
    let prompt = Context::new(
        1,
        parent.clone(),
        Kind::Prompt {
            data: text(Role::User, "invalid"),
            sources: None,
        },
    );
    let user = Context::new(1, parent.clone(), Kind::message(text(Role::User, "task")));
    let spawn = Context::new(
        2,
        child.clone(),
        Kind::Spawn {
            parent: Some(1),
            data: None,
        },
    );
    let response = |turn: &TurnId| {
        Context::new(
            2,
            turn.clone(),
            Kind::message(text(Role::Assistant, "response")),
        )
    };
    let nodes = fold(vec![
        Context::new(
            3,
            TurnId::generate(),
            Kind::Spawn {
                parent: Some(1),
                data: None,
            },
        ),
        root_spawn(&parent),
        spawn,
        prompt.clone(),
        response(&parent),
        user,
        response(&parent),
        response(&child),
        Context::new(2, child.clone(), Kind::message(text(Role::User, "own"))),
        response(&parent),
        response(&child),
    ]);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].contexts().len(), 1);
    assert_eq!(
        nodes[1].contexts().messages(),
        [text(Role::User, "own"), text(Role::Assistant, "response")]
    );
    assert_eq!(nodes[1].phase(), Phase::Done);
    let mut projection = Contexts::default();
    assert!(!projection.push(prompt));
}

#[test]
fn appending_after_a_truncated_tail_preserves_the_next_record() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"{\"node\":").unwrap();
    let record = root_spawn(&TurnId::generate());
    Log::open(file.path()).append(&record).unwrap();
    let records = Log::read(file.path());
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, record.id);
}

#[test]
fn aborting_after_tool_delivery_restores_an_aborted_continuation() {
    let mut s = Session::new();
    s.enqueue("first");
    s.call(tool(false, false));
    s.complete(2, text(Role::Assistant, "ok"), None);
    s.apply(Event::Abort { node: 1 });
    let nodes = fold(s.records());
    assert_eq!(nodes[0].phase(), Phase::Aborted);
}

#[test]
fn cancelling_only_the_tool_preserves_the_parents_completed_continuation() {
    let mut s = Session::new();
    s.enqueue("first");
    s.call(tool(false, false));
    s.apply(Event::Abort { node: 2 });
    s.complete(1, text(Role::Assistant, "continued"), None);
    let nodes = fold(s.records());
    assert_eq!(nodes[0].phase(), Phase::Done);
    assert_eq!(
        nodes[0].contexts().messages(),
        s.tree.node(1).unwrap().contexts().messages()
    );
    assert_eq!(nodes[1].phase(), Phase::Aborted);
}

#[test]
fn delayed_approval_keeps_the_detached_tools_original_turn() {
    let mut s = Session::new();
    s.enqueue("first");
    let original = s.tree.node(1).unwrap().turn_id().clone();
    let mut spawn = tool(true, false);
    Arc::make_mut(&mut spawn.info).options.approval = true;
    s.call(spawn);
    s.complete(1, text(Role::Assistant, "started"), None);
    s.enqueue("second");
    s.apply(Event::Approve {
        node: 2,
        call_id: "call".into(),
    });
    let restored = fold(s.records());
    assert_eq!(restored[1].by_turn(), Some(&original));
    assert_eq!(restored[1].current_turn().len(), 1);
    assert_eq!(
        restored[1].current_turn()[0].message_data().unwrap().role,
        Role::Tool
    );
    s.complete(2, text(Role::Assistant, "result"), None);
    s.complete(1, text(Role::Assistant, "second done"), None);
    s.complete(1, text(Role::Assistant, "all done"), None);
    s.verify_restore();
}

#[test]
fn late_job_events_are_ignored_while_the_next_task_is_running() {
    let mut s = Session::new();
    s.enqueue("first");
    let old_job = s.tree.node(1).unwrap().job().unwrap();
    s.enqueue("next");
    s.complete(1, text(Role::Assistant, "first done"), None);
    let current_job = s.tree.node(1).unwrap().job().unwrap();
    assert_ne!(old_job, current_job);

    let mut events = s.events.resubscribe();
    let record_count = s.records().len();
    let delta = vec![BlockDelta {
        index: 0,
        content: Content::new_text("fragment"),
    }];
    s.apply(Event::Delta {
        node: 1,
        job: old_job,
        delta: delta.clone(),
    });
    s.apply(Event::ToolDelta {
        node: 1,
        job: old_job,
        call_id: "expired".into(),
        delta: vec![],
    });
    s.apply(Event::Failed {
        node: 1,
        job: Some(old_job),
        error: "late failure".into(),
    });
    s.apply(Event::Completed {
        job: old_job,
        node: 1,
        result: Kind::message(text(Role::Assistant, "late answer")),
        plan: None,
    });
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    assert_eq!(s.tree.node(1).unwrap().job(), Some(current_job));

    s.apply(Event::Delta {
        node: 1,
        job: current_job,
        delta: delta.clone(),
    });
    assert!(
        matches!(events.try_recv().unwrap(), Context { node: 1, data: Kind::Delta { delta: received }, .. } if received == delta)
    );
    assert_eq!(s.records().len(), record_count);
    s.complete(1, text(Role::Assistant, "next done"), None);
    assert_eq!(
        s.tree.node(1).unwrap().contexts().messages(),
        [
            text(Role::User, "first"),
            text(Role::Assistant, "first done"),
            text(Role::User, "next"),
            text(Role::Assistant, "next done"),
        ]
    );
    s.verify_restore();
}

#[test]
fn pending_inputs_wait_for_all_tools_including_approvals_and_denials() {
    let mut s = Session::new();
    s.enqueue("task");
    let calls = ["read", "write"];
    let steps = calls
        .iter()
        .map(|&id| {
            Step::Spawn(
                Spawn::new(
                    tool_id(),
                    id,
                    json!({"op":id}),
                    CallOptions {
                        approval: true,
                        ..Default::default()
                    },
                )
                .unwrap(),
            )
        })
        .collect();
    s.complete(1, tool_requests(&calls), Some(Plan { steps }));
    let mut approvals = Vec::new();
    while let Ok(event) = s.events.try_recv() {
        if let Kind::Approve {
            call_id,
            tool,
            args,
            ..
        } = event.data
        {
            approvals.push((event.node, call_id, tool, args));
        }
    }
    assert_eq!(
        approvals,
        [
            (2, "read".into(), tool_id(), json!({"op": "read"})),
            (3, "write".into(), tool_id(), json!({"op": "write"})),
        ]
    );
    let approve = |node, id: &str| Event::Approve {
        node,
        call_id: id.into(),
    };
    let deny = |node, id: &str| Event::Deny {
        node,
        call_id: id.into(),
        reason: "denied".into(),
    };
    assert!(s.tree.reduce(approve(2, "write")).is_empty());
    assert!(s.tree.reduce(deny(3, "read")).is_empty());
    assert!(matches!(
        s.events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    let turn = s.tree.node(1).unwrap().turn_id().clone();
    s.enqueue("before denial");
    s.apply(deny(3, "write"));
    let restored = fold(s.records());
    for child in [s.tree.node(3).unwrap(), &restored[2]] {
        assert_eq!(child.outcome(), Some(Outcome::Denied));
        let turn = child.current_turn();
        assert_eq!(turn.len(), 2);
        assert_eq!(
            turn[0].message_data(),
            Some(&Message::new(
                Role::Tool,
                vec![Content::new_tool_req(
                    "write",
                    "local_m_demo_m_test_m_tool",
                    Some(r#"{"op":"write"}"#)
                )],
            ))
        );
        assert_eq!(
            turn[1].message_data(),
            Some(&text(Role::Assistant, "denied"))
        );
        assert_eq!(turn[1].stop_reason(), Some(StopReason::Denied));
    }
    assert_eq!(s.tree.node(1).unwrap().pending().len(), 1);
    s.apply(approve(2, "read"));
    s.enqueue("after approval");
    assert!(s.tree.reduce(deny(2, "read")).is_empty());
    assert!(s.tree.reduce(approve(3, "write")).is_empty());
    let parent = s.tree.node(1).unwrap();
    assert_eq!(parent.phase(), Phase::Awaiting);
    assert_eq!(parent.job(), None);
    assert_eq!(parent.pending().len(), 2);
    s.complete(2, text(Role::Assistant, "success"), None);
    let parent = s.tree.node(1).unwrap();
    assert_eq!(parent.phase(), Phase::Running);
    assert_eq!(parent.turn_id(), &turn);
    assert!(parent.pending().is_empty());
    assert_eq!(
        &parent.contexts().messages()[2..],
        &[
            tool_result("write", "denied"),
            tool_result("read", "success"),
            Message::new(
                Role::User,
                vec![
                    Content::new_text("before denial"),
                    Content::new_text("after approval")
                ],
            ),
        ]
    );
    s.complete(1, text(Role::Assistant, "done"), None);
    assert!(s.tree.is_quiescent());
    s.verify_restore();
}

#[test]
fn duplicate_call_ids_fail_before_dispatching_any_step() {
    let calls = ["a", "a"];
    let mut s = Session::new();
    s.enqueue("task");
    let steps = calls
        .iter()
        .map(|&id| Step::Spawn(Spawn::new(tool_id(), id, Value::Null, Default::default()).unwrap()))
        .collect();
    s.complete(1, tool_requests(&calls), Some(Plan { steps }));
    let records = s.records();
    let faults: Vec<_> = records
        .iter()
        .filter_map(|record| match &record.data {
            Kind::Fault { error, .. } => Some(error.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(faults, ["the result repeats a tool call ID"]);
    assert_eq!(
        s.tree.node(1).unwrap().contexts().messages(),
        [text(Role::User, "task"), text(Role::Assistant, faults[0]),]
    );
    assert_eq!(s.tree.all_node_ids(), [1]);
    assert!(s.tree.is_quiescent());
    s.verify_restore();
}

#[test]
fn replay_does_not_reuse_a_tool_result_when_a_later_call_repeats_the_id() {
    let mut s = Session::new();
    s.enqueue("task");
    s.call(tool(false, false));
    s.complete(2, text(Role::Assistant, "first"), None);
    s.call(tool(false, false));
    let nodes = fold(s.records());
    let root = &nodes[0];
    assert_eq!(root.phase(), Phase::Aborted);
    assert_eq!(root.current_turn().len(), 4);
    let last = root.contexts().last_message().unwrap();
    assert_eq!(last.stop_reason(), Some(StopReason::ToolCalls));
    assert_eq!(last.message_data(), Some(&tool_requests(&["call"])));
    assert_eq!(
        root.contexts().messages(),
        [
            text(Role::User, "task"),
            tool_requests(&["call"]),
            tool_result("call", "first"),
        ]
    );
}

#[test]
fn replay_keeps_invalid_tool_batches_for_display_and_sends_only_complete_batches() {
    let turn = TurnId::generate();
    let message = |data| Context::new(1, turn.clone(), Kind::message(data));
    let request = |ids: &[&str]| {
        Context::new(
            1,
            turn.clone(),
            Kind::message_with(tool_requests(ids), StopReason::ToolCalls),
        )
    };
    let result = |id: &str| message(tool_result(id, true));
    let entries = [
        message(text(Role::User, "task")),
        result("orphan"),
        request(&[" "]),
        result(" "),
        request(&["same", "same"]),
        result("same"),
        result("same"),
        request(&["one", "missing"]),
        result("one"),
        request(&["wrong"]),
        result("other"),
        request(&["duplicate"]),
        result("duplicate"),
        result("duplicate"),
        request(&["expected"]),
        result("expected"),
        result("extra"),
        message(text(Role::User, "more input")),
        request(&["a", "b"]),
        result("b"),
        result("a"),
        message(text(Role::Assistant, "finished")),
    ];
    let nodes = fold(
        [root_spawn(&turn)]
            .into_iter()
            .chain(entries.iter().cloned()),
    );
    let root = &nodes[0];
    assert_eq!(root.phase(), Phase::Done);
    assert!(
        root.current_turn()
            .iter()
            .map(|entry| &entry.id)
            .eq(entries.iter().map(|entry| &entry.id))
    );
    assert_eq!(
        root.contexts().messages(),
        [
            text(Role::User, "task"),
            text(Role::User, "more input"),
            tool_requests(&["a", "b"]),
            tool_result("b", true),
            tool_result("a", true),
            text(Role::Assistant, "finished"),
        ]
    );
}

#[test]
fn shutdown_stops_background_work_without_starting_another_user_round() {
    let mut s = Session::new();
    s.enqueue("first");
    s.call(tool(true, false));
    s.complete(1, text(Role::Assistant, "started"), None);
    s.apply(Event::Shutdown);
    assert!(s.tree.is_quiescent());
    assert_eq!(s.tree.node(1).unwrap().phase(), Phase::Done);
    assert!(s.tree.node(1).unwrap().pending().is_empty());
    assert_eq!(s.tree.node(2).unwrap().phase(), Phase::Aborted);
}

#[test]
fn adjacent_inputs_after_recovery_do_not_mix_turns() {
    let mut s = Session::new();
    s.enqueue("first");
    s.complete(1, text(Role::Assistant, "answered"), None);
    s.enqueue("task");
    s.call(tool(false, false));
    s.enqueue("task");
    s.enqueue("detail");
    s.complete(2, tool_result("call", true), None);

    // Lose the parent's entire tool exchange before the continuation finishes.
    let records = s.records().into_iter().filter(|entry| {
        entry.node != 1
            || (entry.stop_reason() != Some(StopReason::ToolCalls)
                && !entry.message_data().is_some_and(|msg| msg.role.is_tool()))
    });
    s.tree = Tree::restore(
        fold(records),
        broadcast::channel(16).0,
        Arc::new(Router::new()),
    );
    let root = s.tree.node(1).unwrap();
    let interrupted = root.turn_id().clone();
    assert_eq!(root.phase(), Phase::Aborted);
    assert!(root.turn_output().is_none());
    assert_eq!(root.current_turn().len(), 2);
    let queued = Message::new(
        Role::User,
        vec![Content::new_text("task"), Content::new_text("detail")],
    );
    assert_eq!(
        root.contexts().last_message().unwrap().message_data(),
        Some(&queued)
    );

    s.enqueue("task");
    let root = s.tree.node(1).unwrap();
    assert_ne!(root.turn_id(), &interrupted);
    assert_eq!(root.current_turn().len(), 1);
    assert_eq!(root.contexts().turn(&interrupted).len(), 2);
    assert!(root.turn_output().is_none());
    assert_eq!(
        &root.contexts().messages()[2..],
        &[text(Role::User, "task"), queued, text(Role::User, "task")]
    );
}

#[test]
fn a_reopened_session_skips_the_unfinished_call_and_accepts_a_new_task() {
    let mut s = Session::new();
    s.enqueue("interrupted task");
    s.call(tool(false, false));
    s.tree = Tree::restore(
        fold(s.records()),
        broadcast::channel(16).0,
        Arc::new(Router::new()),
    );
    assert!(s.tree.is_quiescent());
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.current_turn().len(), 2);
    assert_eq!(
        root.current_turn()[1].stop_reason(),
        Some(StopReason::ToolCalls)
    );
    assert_eq!(
        root.contexts().messages(),
        [text(Role::User, "interrupted task")]
    );
    s.prompt(Role::System, "new prompt");
    s.enqueue("next task");
    assert_eq!(
        s.tree.node(1).unwrap().contexts().messages(),
        [
            text(Role::User, "interrupted task"),
            text(Role::System, "new prompt"),
            text(Role::User, "next task"),
        ]
    );
    s.call(tool(false, false));
    s.complete(3, text(Role::Assistant, "ok"), None);
    s.complete(1, text(Role::Assistant, "done"), None);
    assert_eq!(
        &s.tree.node(1).unwrap().contexts().messages()[3..],
        &[
            tool_requests(&["call"]),
            tool_result("call", "ok"),
            text(Role::Assistant, "done"),
        ]
    );
    s.verify_restore();
}

#[test]
fn a_missing_fork_spawn_does_not_hide_the_completed_parent() {
    let mut s = Session::new();
    s.enqueue("parent");
    s.call(model_call(
        "call",
        "child",
        CallOptions {
            fork: true,
            ..Default::default()
        },
    ));

    s.complete(
        2,
        tool_requests(&["call"]),
        Some(Plan {
            steps: vec![Step::Spawn(tool(false, false))],
        }),
    );
    let job = s.tree.node(3).unwrap().job().unwrap();
    s.apply(Event::Failed {
        node: 3,
        job: Some(job),
        error: "tool failed".into(),
    });
    s.complete(2, text(Role::Assistant, "child done"), None);
    s.complete(1, text(Role::Assistant, "parent done"), None);
    assert!(s.tree.is_quiescent());
    let records = s
        .records()
        .into_iter()
        .filter(|entry| entry.node != 2 || !matches!(entry.data, Kind::Spawn { .. }));
    let nodes = fold(records);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].phase(), Phase::Done);
    assert_eq!(
        nodes[0].contexts().messages(),
        s.tree.node(1).unwrap().contexts().messages()
    );
}

#[test]
fn queued_inputs_run_once_even_if_all_record_effects_are_discarded() {
    let mut tree = Tree::new(broadcast::channel(8).0, Arc::new(Router::new()));
    let enqueue = |input| Event::Enqueue {
        config: None,
        node: None,
        input: text(Role::User, input),
    };
    let effects = tree.reduce(enqueue("first"));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Launch { node: 1, .. }))
    );
    assert!(tree.reduce(enqueue("later")).is_empty());
    assert_eq!(tree.node(1).expect("root").pending().len(), 1);
    for reply in ["first reply", "second reply"] {
        let job = tree.node(1).unwrap().job().unwrap();
        tree.reduce(Event::Completed {
            node: 1,
            job,
            result: Kind::message(text(Role::Assistant, reply)),
            plan: None,
        });
    }
    assert!(tree.is_quiescent());
    assert_eq!(
        tree.node(1).unwrap().contexts().messages(),
        [
            text(Role::User, "first"),
            text(Role::Assistant, "first reply"),
            text(Role::User, "later"),
            text(Role::Assistant, "second reply"),
        ]
    );
}

#[test]
fn model_approval_precedes_launch_and_cannot_be_replayed() {
    for background in [false, true] {
        let mut s = Session::new();
        s.enqueue("delegate");
        let spawn = model_call(
            "call",
            "review me",
            CallOptions {
                approval: true,
                mode: if background {
                    Mode::Background
                } else {
                    Mode::Sync
                },
                ..Default::default()
            },
        );
        s.call(spawn);
        let child = s.tree.node(2).expect("child");
        assert_eq!(child.phase(), Phase::Suspended);
        assert!(child.job().is_none());
        assert_eq!(s.tree.node(1).expect("parent").job().is_some(), background);
        let mut approvals = 0;
        while let Ok(event) = s.events.try_recv() {
            if let Kind::Approve {
                call_id,
                args,
                options,
                ..
            } = event.data
            {
                assert_eq!(call_id, "call");
                assert_eq!(args, json!([Content::new_text("review me")]));
                assert_eq!(options.mode.is_background(), background);
                approvals += 1;
            }
        }
        assert_eq!(approvals, 1);
        let approve = || Event::Approve {
            node: 2,
            call_id: "call".into(),
        };
        s.apply(approve());
        let child = s.tree.node(2).expect("approved child");
        assert!(child.job().is_some());
        assert_eq!(child.contexts().messages(), [text(Role::User, "review me")]);
        assert!(s.tree.reduce(approve()).is_empty());
    }
}

#[test]
fn denied_and_cancelled_forks_keep_input_and_history_for_later_turns() {
    for abort in [true, false] {
        let mut s = Session::new();
        s.enqueue("unapproved history");
        s.complete(1, text(Role::Assistant, "previous answer"), None);
        s.prompt(Role::System, "unapproved prompt");
        s.enqueue("delegate");
        s.call(model_call(
            "call",
            "unapproved",
            CallOptions {
                fork: true,
                approval: true,
                ..Default::default()
            },
        ));
        s.apply(Event::Enqueue {
            config: None,
            node: Some(2),
            input: text(Role::User, "extra"),
        });
        s.apply(Event::AppendPrompt {
            node: Some(2),
            prompt: text(Role::System, "extra"),
        });
        let mut history = vec![
            text(Role::User, "unapproved history"),
            text(Role::Assistant, "previous answer"),
            text(Role::System, "unapproved prompt"),
            text(Role::User, "unapproved"),
        ];
        let waiting = s.tree.node(2).expect("waiting");
        assert!(waiting.pending().is_empty());
        assert!(waiting.job().is_none());
        assert_eq!(waiting.contexts().messages(), history);
        let interrupted = fold(s.records());
        assert_eq!(interrupted[1].phase(), Phase::Aborted);
        assert_eq!(interrupted[1].contexts().messages(), history);
        s.apply(if abort {
            Event::Abort { node: 2 }
        } else {
            Event::Deny {
                node: 2,
                call_id: "call".into(),
                reason: "denied".into(),
            }
        });
        history.push(text(
            Role::Assistant,
            if abort { "aborted" } else { "denied" },
        ));
        let mut restored = Tree::restore(
            fold(s.records()),
            broadcast::channel(16).0,
            Arc::new(Router::new()),
        );
        assert_eq!(
            restored.node(2).unwrap().turn_id(),
            s.tree.node(2).unwrap().turn_id()
        );
        for tree in [&mut s.tree, &mut restored] {
            let denied = tree.node(2).unwrap();
            assert!(denied.spawn().unwrap().options.fork);
            assert!(denied.job().is_none());
            assert_eq!(denied.contexts().messages(), history);
            assert_eq!(
                denied.outcome(),
                Some(if abort {
                    Outcome::Cancelled
                } else {
                    Outcome::Denied
                })
            );
            assert!(denied.task_result().error.is_some());
            tree.reduce(Event::Enqueue {
                config: None,
                node: Some(2),
                input: text(Role::User, "new"),
            });
            let child = tree.node(2).unwrap();
            let mut expected = history.clone();
            expected.push(text(Role::User, "new"));
            assert_eq!(child.contexts().messages(), expected);
            tree.reduce(Event::Completed {
                node: 2,
                job: child.job().unwrap(),
                result: Kind::message(tool_requests(&["call"])),
                plan: Some(Plan {
                    steps: vec![Step::Spawn(tool(false, true))],
                }),
            });
            let nested = tree.node(3).unwrap().contexts();
            assert_eq!(nested.len(), history.len() + 1);
            assert_eq!(nested.messages(), history);
        }
    }
}

#[test]
fn cancellation_preserves_started_inputs_without_repeating_them_on_resume() {
    let mut s = Session::new();
    s.enqueue("parent");
    s.call(model_call("model", "original", CallOptions::default()));
    s.complete(
        2,
        tool_requests(&["call"]),
        Some(Plan {
            steps: vec![Step::Spawn(tool(false, false))],
        }),
    );
    s.apply(Event::Abort { node: 2 });
    let child = s.tree.node(2).unwrap();
    assert_eq!(
        child.current_turn()[0].message_data(),
        Some(&text(Role::User, "original"))
    );
    let tool = s.tree.node(3).unwrap();
    assert_eq!(tool.current_turn().len(), 2);
    assert_eq!(
        tool.current_turn()[0].message_data(),
        Some(&Message::new(
            Role::Tool,
            vec![Content::new_tool_req(
                "call",
                "local_m_demo_m_test_m_tool",
                Some("{}")
            )]
        ))
    );
    assert_eq!(child.outcome(), Some(Outcome::Cancelled));
    assert_eq!(s.tree.node(3).unwrap().outcome(), Some(Outcome::Cancelled));
    assert_eq!(s.tree.node(1).unwrap().phase(), Phase::Running);
    s.apply(Event::Enqueue {
        node: Some(2),
        input: text(Role::User, "new"),
        config: None,
    });
    let resumed = s.tree.node(2).unwrap();
    assert_eq!(resumed.current_turn().len(), 1);
    assert_eq!(
        resumed.current_turn()[0].message_data(),
        Some(&text(Role::User, "new"))
    );
    assert!(resumed.by_turn().is_none());
}

#[test]
fn log_iterator_preserves_the_boundary_between_updates_and_user_input() {
    let mut s = Session::new();
    s.prompt(Role::System, &"prefix".repeat(20_000));
    s.prompt(Role::User, "system update");
    s.prompt(Role::User, "extra context");
    let input = format!("{}\nsecond line", "用户内容".repeat(100));
    s.apply(Event::Enqueue {
        config: None,
        node: None,
        input: Message::new(
            Role::User,
            vec![
                Content::new_text(&input),
                Content::new_image("abc"),
                Content::new_text("more"),
            ],
        ),
    });
    let (data, prompts) = Log::iter(&s.path)
        .find_map(|entry| match entry.data {
            Kind::Message { data, prompts, .. } if data.role.is_user() => Some((data, prompts)),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        prompts,
        [
            Content::new_text("system update"),
            Content::new_text("extra context")
        ]
    );
    assert_eq!(
        data.content,
        [
            Content::new_text(input),
            Content::new_image("abc"),
            Content::new_text("more")
        ]
    );
    let expected = Message::new(
        Role::User,
        prompts.into_iter().chain(data.content).collect(),
    );
    let history = s.tree.node(1).unwrap().contexts();
    let request = history.messages();
    assert_eq!(request[1], expected);
    assert_eq!(history.messages(), request);
    assert_eq!(
        history.entries()[1].message_data().unwrap().content.len(),
        3
    );
    s.complete(1, text(Role::Assistant, "ok"), None);
    s.verify_restore();
}

#[test]
fn task_status_preserves_creation_time_and_ignores_late_records_for_an_older_task() {
    let first_turn = TurnId::generate();
    let mut spawn = root_spawn(&first_turn);
    spawn.at = 10;
    let first = Context::new(
        1,
        first_turn.clone(),
        Kind::message(text(Role::User, "first")),
    );
    let mut second = Context::new(
        1,
        TurnId::generate(),
        Kind::message(text(Role::User, "second")),
    );
    second.at = 80;
    let mut answer = Context::new(
        1,
        second.turn_id.clone(),
        Kind::message(text(Role::Assistant, "second answer")),
    );
    answer.at = 100;
    let mut stale = Context::new(
        1,
        first_turn,
        Kind::message_with(text(Role::Assistant, "first failed"), StopReason::Failed),
    );
    stale.at = 120;
    let snapshot = TaskSnapshot::new(fold(vec![spawn, first, second, answer, stale]));
    let node = snapshot.node(1).unwrap();
    let status = serde_json::to_value(node).unwrap();
    assert_eq!(node.contexts().len(), 3);
    assert_eq!(node.created_at(), 10);
    assert_eq!(status["created_at"], 10);
    assert_eq!(status["phase"], "done");
    assert_eq!(node.outcome(), Some(Outcome::Succeeded));
    assert_eq!(node.task_result().output, Some(json!("second answer")));
}

#[test]
fn delayed_background_fork_keeps_the_dispatch_turn_and_its_prompt_boundary() {
    let mut s = Session::new();
    s.enqueue("history");
    s.complete(1, text(Role::Assistant, "previous"), None);
    s.prompt(Role::System, "inherited");
    s.prompt(Role::User, "only parent");
    s.enqueue("dispatch");
    let dispatch = s.tree.node(1).unwrap().turn_id().clone();
    s.call(model_call(
        "call",
        "child input",
        CallOptions {
            mode: Mode::Background,
            approval: true,
            fork: true,
        },
    ));
    let child = s.tree.node(2).unwrap();
    let delegated = child.turn_id().clone();
    assert_ne!(dispatch, delegated);
    assert_eq!(child.by_turn(), Some(&dispatch));
    assert_eq!(child.current_turn().len(), 1);
    assert_eq!(
        child.current_turn()[0].message_data(),
        Some(&text(Role::User, "child input"))
    );
    assert!(child.turn_output().is_none());
    assert!(child.spawn().unwrap().options.fork);
    let status = serde_json::to_value(child).unwrap();
    assert_eq!(status["phase"], "suspended");
    assert_eq!(status["background"], true);
    assert!(status.get("spawn").is_none());
    assert!(status.get("contexts").is_none() && status.get("pending").is_none());
    assert!(!status.to_string().contains("child input"));
    assert!(!status.to_string().contains("previous"));
    assert_eq!(
        s.records().iter().filter(|entry| entry.node == 2).count(),
        2
    );
    s.complete(1, text(Role::Assistant, "started"), None);
    s.enqueue("while waiting");
    let other = s.tree.node(1).unwrap().turn_id().clone();
    s.apply(Event::Approve {
        node: 2,
        call_id: "call".into(),
    });
    let child = s.tree.node(2).unwrap();
    assert_eq!(child.turn_id(), &delegated);
    assert_eq!(child.by_turn(), Some(&dispatch));
    assert_eq!(
        child.contexts().messages(),
        [
            text(Role::User, "history"),
            text(Role::Assistant, "previous"),
            text(Role::System, "inherited"),
            text(Role::User, "child input"),
        ]
    );
    assert_eq!(child.contexts().entries()[2].turn_id, dispatch);
    assert_eq!(child.current_turn().len(), 1);
    s.complete(2, text(Role::Assistant, "child done"), None);
    s.complete(1, text(Role::Assistant, "next"), None);
    let root = s.tree.node(1).unwrap();
    assert_ne!(root.turn_id(), &dispatch);
    assert_ne!(root.turn_id(), &other);
    assert!(root.by_turn().is_none());
    assert_eq!(
        root.current_turn()[0].message_data(),
        Some(&text(Role::User, "child done"))
    );
    s.complete(1, text(Role::Assistant, "final"), None);

    let mut approvals = 0;
    let mut spawns = 0;
    while let Ok(event) = s.events.try_recv() {
        if event.node == 2 {
            assert_eq!(event.turn_id, delegated);
            assert_eq!(event.by_turn.as_ref(), Some(&dispatch));
            match &event.data {
                Kind::Approve { .. } => approvals += 1,
                Kind::Spawn {
                    data: Some(spawn), ..
                } => {
                    spawns += 1;
                    assert!(spawn.options.fork);
                }
                _ => (),
            }
        }
        if matches!(event.data, Kind::Prompt { .. }) || !event.prompts().is_empty() {
            assert_eq!(event.turn_id, dispatch);
        }
    }
    assert_eq!((approvals, spawns), (1, 1));
    s.verify_restore();
}

#[test]
fn a_nested_turn_retains_its_parent_when_an_input_joins_the_continuation() {
    let mut s = Session::new();
    s.enqueue("root");
    let root = s.tree.node(1).unwrap().turn_id().clone();
    s.call(model_call("call", "middle", CallOptions::default()));
    let middle = s.tree.node(2).unwrap().turn_id().clone();
    let job = s.tree.node(2).unwrap().job().unwrap();
    s.apply(Event::Delta {
        node: 2,
        job,
        delta: vec![BlockDelta {
            index: 0,
            content: Content::new_text("delta"),
        }],
    });
    s.complete(
        2,
        tool_requests(&["inner"]),
        Some(Plan {
            steps: vec![Step::Spawn(model_call(
                "inner",
                "deep",
                CallOptions {
                    fork: true,
                    ..Default::default()
                },
            ))],
        }),
    );
    let deep = s.tree.node(3).unwrap().turn_id().clone();
    let status = serde_json::to_value(s.tree.node(2).unwrap()).unwrap();
    assert_eq!(status["children"], json!([3]));
    assert_eq!(status["phase"], "awaiting");
    s.apply(Event::Enqueue {
        node: Some(2),
        input: text(Role::User, "clarification"),
        config: None,
    });
    s.complete(3, text(Role::Assistant, "inner reply"), None);
    let resumed = s.tree.node(2).unwrap();
    assert_eq!(resumed.turn_id(), &middle);
    assert_ne!(resumed.job(), Some(job));
    assert_eq!(resumed.phase(), Phase::Running);
    assert!(resumed.turn_output().is_none());
    assert_eq!(
        resumed
            .contexts()
            .last_message()
            .and_then(Context::message_data),
        Some(&text(Role::User, "clarification"))
    );
    assert!(
        resumed
            .current_turn()
            .iter()
            .all(|entry| entry.by_turn.as_ref() == Some(&root))
    );
    s.complete(2, text(Role::Assistant, "middle reply"), None);
    s.complete(1, text(Role::Assistant, "end"), None);
    let mut delta = false;
    while let Ok(event) = s.events.try_recv() {
        let (turn, by_turn) = match event.node {
            1 => (&root, None),
            2 => (&middle, Some(&root)),
            3 => (&deep, Some(&middle)),
            _ => unreachable!(),
        };
        assert_eq!(&event.turn_id, turn);
        assert_eq!(event.by_turn.as_ref(), by_turn);
        delta |= matches!(event.data, Kind::Delta { .. });
    }
    assert!(delta);
    s.verify_restore();
}
