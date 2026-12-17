use agent::context::{Context, Kind, TurnId};
use agent::log::Log;
use ai::{Content, Message, Role};
use std::io::Write;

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

use agent::block::BlockDelta;
use agent::context::{Contexts, StopReason};
use agent::log::fold;
use agent::tools::{CallOptions, Mode};
use agent::tree::event::{Effect, Event};
use agent::tree::{NodeId, Outcome, Phase, Plan, Spawn, SpawnTarget, Step, TaskSnapshot, Tree};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use tokio::sync::broadcast;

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

struct Session {
    tree: Tree,
    events: broadcast::Receiver<Context>,
    path: tempfile::TempPath,
    log: Option<Log>,
}

impl Session {
    fn new() -> Self {
        let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        let (events, receiver) = broadcast::channel(256);
        Self {
            tree: Tree::new(events),
            events: receiver,
            log: Some(Log::open(&path)),
            path,
        }
    }

    fn apply(&mut self, event: Event) {
        let mut effects = VecDeque::from(self.tree.reduce(event));
        let mut failures = VecDeque::new();
        loop {
            match effects.pop_front() {
                Some(Effect::Record(context)) => {
                    if let Some(log) = &mut self.log
                        && let Err(error) = log.append(&context)
                        && !matches!(context.data, Kind::Fault { .. })
                    {
                        failures.push_back(Event::RecordFailed {
                            record: context,
                            error: error.to_string(),
                        });
                    }
                }
                Some(_) => (),
                None => match failures.pop_front() {
                    Some(event) => effects.extend(self.tree.reduce(event)),
                    None => break,
                },
            }
        }
    }

    fn enqueue(&mut self, value: &str) {
        self.apply(Event::Enqueue {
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
            tool_requests(&[spawn.call_id().unwrap()]),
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
        let restored = Tree::restore(fold(records), broadcast::channel(2).0);
        assert_eq!(restored.all_node_ids(), self.tree.all_node_ids());
        assert!(restored.is_quiescent());
        for live in self.tree.nodes() {
            let node = restored.node(live.id()).unwrap();
            assert_eq!(node.phase(), live.phase());
            assert_eq!(node.outcome(), live.outcome());
            assert_eq!(node.created_at(), live.created_at());
            assert_eq!(node.task_result().output, live.task_result().output);
            assert_eq!(node.turn_id(), live.turn_id());
            assert_eq!(node.by_turn(), live.by_turn());
            assert!(node.waiting_children().is_empty());
            assert_eq!(node.children(), live.children());
            assert!(
                restored.restorable(node.id())
                    && node.delivered()
                    && node.pending().is_empty()
                    && node.job().is_none()
            );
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

fn tool(detached: bool, fork: bool) -> Spawn {
    Spawn {
        tool: "tool".into(),
        options: CallOptions {
            mode: if detached {
                Mode::Background
            } else {
                Mode::Sync
            },
            fork,
            ..Default::default()
        },
        target: SpawnTarget::Tool {
            call_id: "call".into(),
            params: Some(json!({})),
        },
    }
}

fn model_call(id: &str, input: &str, options: CallOptions) -> Spawn {
    Spawn {
        tool: "model".into(),
        options,
        target: SpawnTarget::Model {
            call_id: Some(id.into()),
            input: vec![Content::new_text(input)],
        },
    }
}

#[test]
fn prompts_wait_for_input_and_only_system_prompts_enter_the_projection() {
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
    assert_eq!(
        kinds,
        [
            "spawn",
            "prompt_update",
            "prompt",
            "prompt",
            "message",
            "message"
        ]
    );
    s.verify_restore();
}

fn run_tool_chain(s: &mut Session) {
    s.enqueue("first");
    s.complete(1, text(Role::Assistant, "answer"), None);
    s.enqueue("second");
    let turn = s.tree.node(1).unwrap().turn_id().clone();
    s.call(tool(false, true));
    let child = s.tree.node(2).unwrap();
    assert_eq!(child.contexts().len(), 2);
    s.enqueue("queued");
    s.prompt(Role::System, "later");
    s.complete(
        2,
        Message::new(
            Role::Tool,
            vec![Content::new_tool_result("call", json!({"n": 3}))],
        ),
        None,
    );
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.pending().len(), 2);
    assert_eq!(
        root.contexts()
            .last_message()
            .and_then(Context::message_data)
            .unwrap()
            .content,
        [Content::new_tool_result("call", json!({"n": 3}))]
    );
    assert_eq!(root.turn_id(), &turn);
    let child = s.tree.node(2).unwrap();
    let output = child.turn_output().unwrap();
    assert_eq!(output.by_turn.as_ref(), Some(&turn));
    assert_eq!(&output.turn_id, child.turn_id());
    assert_ne!(output.turn_id, turn);
    s.complete(1, text(Role::Assistant, "finished"), None);
    let root = s.tree.node(1).unwrap();
    assert_eq!(
        &root.contexts().messages()[6..],
        &[text(Role::System, "later"), text(Role::User, "queued")]
    );
    s.complete(1, text(Role::Assistant, "last"), None);
}

#[test]
fn tool_continuation_and_fork_survive_restart_and_writer_failures() {
    let mut normal = Session::new();
    run_tool_chain(&mut normal);
    normal.verify_restore();
    for log in [None, Some(Log::memory())] {
        let failing = log.is_some();
        let mut s = Session::new();
        s.log = log;
        run_tool_chain(&mut s);
        assert_eq!(s.tree.all_node_ids(), normal.tree.all_node_ids());
        for node in normal.tree.nodes() {
            let other = s.tree.node(node.id()).unwrap();
            assert_eq!(node.phase(), other.phase());
            assert_eq!(node.contexts().messages(), other.contexts().messages());
            assert_eq!(node.children(), other.children());
            assert_eq!(s.tree.restorable(node.id()), !failing);
        }
        let mut faults = 0;
        while let Ok(entry) = s.events.try_recv() {
            faults += usize::from(matches!(entry.data, Kind::Fault { .. }));
        }
        assert_eq!(faults, if failing { 2 } else { 0 });
    }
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
    s.tree = Tree::restore(fold(s.records()), broadcast::channel(16).0);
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
    let history = s.tree.node(1).unwrap().contexts().messages();
    s.apply(Event::Enqueue {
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
    assert_eq!(root.waiting_children(), &[3]);
    let status = serde_json::to_value(root).unwrap();
    assert_eq!(status["waiting_for"]["node_ids"], json!([3]));
    s.complete(2, text(Role::Assistant, "second child answer"), None);
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.phase(), Phase::Awaiting);
    assert_eq!(root.contexts().messages(), history);
    assert!(!s.tree.is_quiescent());
    s.complete(3, text(Role::Assistant, "tool answer"), None);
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
        Kind::prompt(text(Role::System, "system prompt")).unwrap(),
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
        Kind::prompt(text(Role::User, "prefix")).unwrap(),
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
    assert!(Kind::prompt(text(Role::Tool, "invalid")).is_none());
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
    spawn.options.approval = true;
    s.call(spawn);
    s.complete(1, text(Role::Assistant, "started"), None);
    s.enqueue("second");
    s.apply(Event::Approve {
        node: 2,
        call_id: "call".into(),
    });
    let restored = fold(s.records());
    assert_eq!(restored[1].by_turn(), Some(&original));
    assert!(restored[1].contexts().is_empty());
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
fn the_parent_waits_for_the_approved_call_after_a_sibling_is_denied() {
    let mut s = Session::new();
    s.enqueue("task");
    let calls = ["read", "write"];
    let steps = calls
        .iter()
        .map(|&id| {
            Step::Spawn(Spawn {
                tool: "tool".into(),
                options: CallOptions {
                    approval: true,
                    ..Default::default()
                },
                target: SpawnTarget::Tool {
                    call_id: id.into(),
                    params: Some(json!({"op":id})),
                },
            })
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
            (2, "read".into(), "tool".into(), json!({"op": "read"})),
            (3, "write".into(), "tool".into(), json!({"op": "write"})),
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
    s.apply(deny(3, "write"));
    s.apply(approve(2, "read"));
    assert!(s.tree.reduce(deny(2, "read")).is_empty());
    assert!(s.tree.reduce(approve(3, "write")).is_empty());
    let parent = s.tree.node(1).unwrap();
    assert_eq!(parent.phase(), Phase::Awaiting);
    assert_eq!(parent.job(), None);
    s.complete(2, text(Role::Assistant, "success"), None);
    let parent = s.tree.node(1).unwrap();
    assert_eq!(parent.phase(), Phase::Running);
    assert_eq!(
        &parent.contexts().messages()[2..],
        &[
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("write", json!("denied"))]
            ),
            Message::new(
                Role::Tool,
                vec![Content::new_tool_result("read", json!("success"))]
            ),
        ]
    );
    s.complete(1, text(Role::Assistant, "done"), None);
    s.verify_restore();
}

#[test]
fn duplicate_call_ids_fail_before_dispatching_any_step() {
    let calls = ["a", "a"];
    let mut s = Session::new();
    s.enqueue("task");
    let steps = calls
        .iter()
        .map(|&id| {
            Step::Spawn(Spawn {
                tool: "tool".into(),
                options: Default::default(),
                target: SpawnTarget::Tool {
                    call_id: id.into(),
                    params: None,
                },
            })
        })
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
fn recovery_matches_each_tool_result_to_one_earlier_call() {
    let mut s = Session::new();
    s.enqueue("task");
    s.call(tool(false, false));
    s.complete(2, text(Role::Assistant, "first"), None);
    s.call(tool(false, false));
    let nodes = fold(s.records());
    let last = nodes[0].contexts().last_message().unwrap();
    assert_eq!(last.stop_reason(), Some(StopReason::Aborted));
    assert_eq!(
        last.message_data().unwrap().content,
        [Content::new_tool_result("call", json!("interrupted"))]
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
fn a_reopened_session_keeps_the_repaired_tool_result_before_the_next_task() {
    let mut s = Session::new();
    s.enqueue("interrupted task");
    s.call(tool(false, false));
    s.tree = Tree::restore(fold(s.records()), broadcast::channel(16).0);
    s.prompt(Role::System, "new prompt");
    s.enqueue("next task");
    s.complete(1, text(Role::Assistant, "done"), None);
    s.verify_restore();
}

#[test]
fn a_failed_fork_suppresses_only_its_branch_and_still_reports_faults() {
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

    let fork = s
        .records()
        .into_iter()
        .find(|e| matches!(&e.data, Kind::Spawn { data: Some(spawn), .. } if spawn.options.fork))
        .unwrap();
    s.apply(Event::RecordFailed {
        record: fork,
        error: "write failed".into(),
    });
    let start = s.records().len();
    s.complete(
        2,
        Message::new(
            Role::Assistant,
            vec![Content::new_tool_req("call", "tool", None::<String>)],
        ),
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
    assert!(!s.tree.restorable(3));
    assert!(s.tree.restorable(1));
    let records = s.records();
    assert!(
        records[start..]
            .iter()
            .all(|entry| entry.node == 1 || matches!(entry.data, Kind::Fault { .. }))
    );
    assert!(
        records[start..]
            .iter()
            .any(|entry| entry.node == 3 && matches!(entry.data, Kind::Fault { .. }))
    );
}

#[test]
fn a_user_task_launches_directly_and_cannot_consume_queued_input_twice() {
    let mut tree = Tree::new(broadcast::channel(8).0);
    let enqueue = |input| Event::Enqueue {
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
fn denied_or_aborted_model_input_never_reaches_a_later_job() {
    for abort in [true, false] {
        let mut s = Session::new();
        s.enqueue("unapproved history");
        s.complete(1, text(Role::Assistant, "previous answer"), None);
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
            node: Some(2),
            input: text(Role::User, "extra"),
        });
        s.apply(Event::AppendPrompt {
            node: Some(2),
            prompt: text(Role::System, "extra"),
        });
        assert!(s.tree.node(2).expect("waiting").pending().is_empty());
        s.apply(if abort {
            Event::Abort { node: 2 }
        } else {
            Event::Deny {
                node: 2,
                call_id: "call".into(),
                reason: "denied".into(),
            }
        });
        assert!(s.tree.node(2).expect("closed").job().is_none());
        assert!(!s.records().iter().any(|event| event.node == 2
            && matches!(&event.data, Kind::Spawn { data: Some(spawn), .. } if spawn.options.fork)));
        let mut restored = Tree::restore(fold(s.records()), broadcast::channel(16).0);
        assert_eq!(
            restored.node(2).unwrap().turn_id(),
            s.tree.node(2).unwrap().turn_id()
        );
        for tree in [&mut s.tree, &mut restored] {
            let denied = tree.node(2).unwrap();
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
                node: Some(2),
                input: text(Role::User, "new"),
            });
            assert!(
                !tree
                    .node(2)
                    .expect("child")
                    .contexts()
                    .messages()
                    .into_iter()
                    .any(|msg| msg.to_text().contains("unapproved"))
            );
        }
    }
}

#[test]
fn log_iterator_preserves_the_boundary_between_updates_and_user_input() {
    let mut s = Session::new();
    s.prompt(Role::System, &"prefix".repeat(20_000));
    s.prompt(Role::User, "system update");
    let input = format!("{}\nsecond line", "用户内容".repeat(100));
    s.apply(Event::Enqueue {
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
    let (data, prefix) = Log::iter(&s.path)
        .find_map(|entry| match entry.data {
            Kind::Message {
                data, prompt_parts, ..
            } if data.role.is_user() => Some((data, prompt_parts)),
            _ => None,
        })
        .unwrap();
    assert_eq!(prefix, Some(1));
    assert_eq!(
        data.content[1..],
        [
            Content::new_text(input),
            Content::new_image("abc"),
            Content::new_text("more")
        ]
    );
    s.complete(1, text(Role::Assistant, "ok"), None);
    s.verify_restore();
}

#[test]
fn task_status_uses_local_timestamps_and_ignores_late_records_for_an_older_task() {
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
    assert_eq!(status["turn_id"], json!(node.turn_id()));
    assert_eq!(status["started_at_ms"], 80);
    assert_eq!(status["finished_at_ms"], 100);
    assert_eq!(status["elapsed_ms"], 20);
    assert_eq!(status["outcome"], "succeeded");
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
    assert!(child.current_turn().is_empty());
    assert!(child.turn_output().is_none());
    let status = serde_json::to_value(child).unwrap();
    assert_eq!(status["by_turn"], json!(dispatch));
    assert_eq!(status["turn_id"], json!(delegated));
    assert_eq!(status["waiting_for"]["reason"], "approval");
    assert!(status.get("contexts").is_none() && status.get("pending").is_none());
    assert!(!status.to_string().contains("child input"));
    assert!(!status.to_string().contains("previous"));
    assert!(s.records().iter().all(|entry| entry.node == 1));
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
        if matches!(event.data, Kind::Prompt { .. } | Kind::PromptUpdate { .. }) {
            assert_eq!(event.turn_id, dispatch);
        }
    }
    assert_eq!((approvals, spawns), (1, 1));
    s.verify_restore();
}

#[test]
fn nested_turns_track_replies_deltas_and_waiting_children_across_continuations() {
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
    assert_eq!(
        status["waiting_for"],
        json!({"reason":"children","node_ids":[3]})
    );
    assert_eq!(status["by_turn"], json!(root));
    assert_eq!(status["turn_id"], json!(middle));
    s.complete(3, text(Role::Assistant, "inner reply"), None);
    let resumed = s.tree.node(2).unwrap();
    assert_eq!(resumed.turn_id(), &middle);
    assert_ne!(resumed.job(), Some(job));
    assert!(resumed.waiting_children().is_empty());
    assert!(resumed.turn_output().is_none());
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

#[test]
fn a_record_failure_reports_the_failed_turn_when_the_next_turn_already_started() {
    let mut s = Session::new();
    s.enqueue("first");
    s.enqueue("next");
    s.complete(1, text(Role::Assistant, "done"), None);
    let failed = s
        .records()
        .into_iter()
        .find(|entry| entry.message_data().is_some_and(|m| m.role.is_assistant()))
        .unwrap();
    let first = failed.turn_id.clone();
    let current = s.tree.node(1).unwrap().turn_id().clone();
    assert_ne!(first, current);
    s.apply(Event::RecordFailed {
        record: failed,
        error: "write failed".into(),
    });
    let log = s.records();
    let fault = log.last().unwrap();
    assert!(matches!(fault.data, Kind::Fault { .. }));
    assert_eq!(fault.turn_id, first);
    assert_eq!(s.tree.node(1).unwrap().turn_id(), &current);
    s.complete(1, text(Role::Assistant, "ok"), None);
    s.verify_restore();
}
