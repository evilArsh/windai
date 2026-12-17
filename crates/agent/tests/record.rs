use agent::context::{Context, Kind};
use agent::log::Log;
use ai::{Content, Message, Role};
use std::io::Write;

#[test]
fn reader_continues_after_invalid_json_and_utf8() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    writeln!(file, "{{broken").unwrap();
    file.write_all(b"\xff\n").unwrap();
    let user = Context::message(1, Message::new(Role::User, vec![Content::new_text("task")]));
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
use std::collections::{HashSet, VecDeque};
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
                            node: context.node,
                            structural: matches!(
                                context.data,
                                Kind::Spawn { .. } | Kind::Fork { .. }
                            ),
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
            result: Context::message(node, result),
            plan,
        });
    }
    fn call(&mut self, spawn: Spawn) {
        self.complete(
            1,
            tool_requests(&["call"]),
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
        let mut anchors = HashSet::new();
        for entry in &records {
            match &entry.data {
                Kind::Message { data, .. } if data.role.is_user() => {
                    assert!(entry.parent_id.is_none());
                    anchors.insert(entry.id.clone());
                }
                Kind::Message { .. } => {
                    assert!(anchors.contains(entry.parent_id.as_ref().unwrap()))
                }
                Kind::Spawn {
                    data: Some(spawn), ..
                } if spawn.is_call() || spawn.options.approval => {
                    assert!(anchors.contains(entry.parent_id.as_ref().unwrap()))
                }
                _ => assert!(entry.parent_id.is_none()),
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
            assert_eq!(node.anchor(), live.anchor());
            assert_eq!(node.children(), live.children());
            assert!(
                node.restorable()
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
    let anchor = s.tree.node(1).unwrap().anchor().unwrap().to_owned();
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
        root.contexts().last().unwrap().content,
        [Content::new_tool_result("call", json!({"n": 3}))]
    );
    assert_eq!(
        root.contexts().entries().last().unwrap().parent_id.as_ref(),
        Some(&anchor)
    );
    assert_eq!(
        s.tree
            .node(2)
            .unwrap()
            .contexts()
            .entries()
            .last()
            .unwrap()
            .parent_id
            .as_ref(),
        Some(&anchor)
    );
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
fn detached_delivery_opens_a_new_task_and_preserves_the_original_tool_anchor() {
    let mut s = Session::new();
    s.enqueue("first");
    let original = s.tree.node(1).unwrap().anchor().unwrap().to_owned();
    s.call(tool(true, false));
    s.complete(1, text(Role::Assistant, "background started"), None);
    s.enqueue("second");
    s.enqueue("third");
    s.complete(2, text(Role::Assistant, "result"), None);
    let output = s.tree.node(2).unwrap().contexts().entries().last().unwrap();
    assert_eq!(output.parent_id.as_ref(), Some(&original));
    s.complete(1, text(Role::Assistant, "second done"), None);
    assert_eq!(
        s.tree.node(1).unwrap().contexts().last().unwrap().content,
        [Content::new_text("third"), Content::new_text("result")]
    );
    s.complete(1, text(Role::Assistant, "last"), None);
    s.verify_restore();
}

#[test]
fn a_late_background_result_reopens_the_parent_after_its_sync_call_finishes() {
    let mut s = Session::new();
    s.enqueue("task");
    let original = s.tree.node(1).unwrap().anchor().unwrap().to_owned();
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
    assert!(matches!(root.contexts().last().unwrap().content.as_slice(),
        [Content::ToolCallRes { call_id, .. }] if call_id == "background"));

    s.complete(3, text(Role::Assistant, "sync done"), None);
    assert_eq!(
        s.tree.node(1).unwrap().contexts().last().unwrap().content,
        [Content::new_tool_result("call", json!("sync done"))]
    );
    s.complete(1, text(Role::Assistant, "sync summarized"), None);
    assert_eq!(s.tree.node(1).unwrap().phase(), Phase::Done);
    assert!(!s.tree.is_quiescent());

    s.complete(2, text(Role::Assistant, "background done"), None);
    let root = s.tree.node(1).unwrap();
    assert_eq!(root.phase(), Phase::Running);
    assert_eq!(
        root.contexts().last(),
        Some(&text(Role::User, "background done"))
    );
    assert_ne!(root.anchor().unwrap(), original);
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
        "call",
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
fn model_result_uses_the_parent_anchor_on_delivery() {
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
        assert_eq!(entry.parent_id.as_deref(), node.anchor());
    }
    assert_ne!(
        s.tree.node(1).unwrap().anchor(),
        s.tree.node(2).unwrap().anchor()
    );
    assert_eq!(
        s.tree.node(1).unwrap().contexts().last().unwrap().content,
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

#[test]
fn aborted_user_anchors_later_messages_and_orphans_do_not_change_the_phase() {
    let mut user = Context::message_with(1, text(Role::User, "task"), StopReason::Aborted);
    user.parent_id = Some("stale".into());
    let mut answer = Context::message(1, text(Role::Assistant, "done"));
    answer.parent_id = Some(user.id.clone());
    let orphan = Context::message_with(
        1,
        text(Role::Assistant, "missing parent"),
        StopReason::Aborted,
    );
    let mut dangling = orphan.clone();
    dangling.parent_id = Some("unknown".into());
    let ids = [user.id.clone(), answer.id.clone()];
    let nodes = fold(vec![
        Context::spawn(1, None, None),
        user,
        answer,
        orphan,
        dangling,
    ]);
    let entries = nodes[0].contexts().entries();
    assert_eq!(
        entries.iter().map(|entry| &entry.id).collect::<Vec<_>>(),
        ids.iter().collect::<Vec<_>>()
    );
    assert_eq!(nodes[0].anchor(), Some(ids[0].as_str()));
    assert_eq!(nodes[0].phase(), Phase::Done);
}

#[test]
fn system_entries_recover_as_independent_prompts_without_a_user_anchor() {
    let message = text(Role::System, "system message");
    let system = Context::message(1, message.clone());
    assert!(matches!(system.data, Kind::Prompt { .. }));
    let mut prompt = Context::prompt(1, text(Role::System, "system prompt")).unwrap();
    prompt.parent_id = Some("unknown".into());
    let mut reply = Context::message(1, text(Role::Assistant, "orphan"));
    reply.parent_id = Some(system.id.clone());
    let nodes = fold(vec![Context::spawn(1, None, None), system, prompt, reply]);
    let root = &nodes[0];
    assert_eq!(
        root.contexts().messages(),
        [message, text(Role::System, "system prompt")]
    );
    assert!(
        root.contexts()
            .entries()
            .iter()
            .all(|entry| matches!(entry.data, Kind::Prompt { .. }) && entry.parent_id.is_none())
    );
    assert!(root.anchor().is_none());
    assert!(root.phase().is_aborted());
}

#[test]
fn recovery_only_accepts_anchors_already_seen_in_user_messages() {
    let prompt = Context::prompt(1, text(Role::User, "prefix")).unwrap();
    let user = Context::message(1, text(Role::User, "task"));
    let mut child = Context::spawn(2, Some(1), None);
    child.parent_id = Some(user.id.clone());
    let response = |id: &str| {
        let mut entry = Context::message(2, text(Role::Assistant, "response"));
        entry.parent_id = Some(id.into());
        entry
    };
    let nodes = fold(vec![
        Context::spawn(3, Some(1), None),
        Context::spawn(1, None, None),
        child,
        prompt.clone(),
        response(&prompt.id),
        response(&user.id),
        user.clone(),
        response(&user.id),
    ]);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].contexts().len(), 1);
    assert!(nodes[1].anchor().is_none());
    assert_eq!(
        nodes[1].contexts().messages(),
        [text(Role::Assistant, "response")]
    );
    assert_eq!(nodes[1].phase(), Phase::Done);
    let mut projection = Contexts::default();
    assert!(!projection.push(prompt));
    assert!(!projection.push(Context::message(1, text(Role::Assistant, "unanchored"))));
    assert!(Context::prompt(1, text(Role::Tool, "invalid")).is_none());
}

#[test]
fn appending_after_a_truncated_tail_preserves_the_next_record() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"{\"node\":").unwrap();
    let record = Context::spawn(1, None, None);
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
fn delayed_approval_keeps_the_detached_tools_original_anchor() {
    let mut s = Session::new();
    s.enqueue("first");
    let original = s.tree.node(1).unwrap().anchor().unwrap().to_owned();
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
    assert_eq!(restored[1].anchor(), Some(original.as_str()));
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
        result: Context::message(1, text(Role::Assistant, "late answer")),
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
    assert_eq!(last.1, StopReason::Aborted);
    assert_eq!(
        last.0.content,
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
        .find(|e| matches!(e.data, Kind::Fork { .. }))
        .unwrap();
    s.apply(Event::RecordFailed {
        node: fork.node,
        structural: true,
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
        assert!(
            !s.records()
                .iter()
                .any(|event| event.node == 2 && matches!(event.data, Kind::Fork { .. }))
        );
        let mut restored = Tree::restore(fold(s.records()), broadcast::channel(16).0);
        assert_eq!(
            restored.node(2).unwrap().anchor(),
            s.tree.node(2).unwrap().anchor()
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
    let mut spawn = Context::spawn(1, None, None);
    spawn.at = 10;
    let first = Context::message(1, text(Role::User, "first"));
    let mut second = Context::message(1, text(Role::User, "second"));
    second.at = 80;
    let mut answer = Context::message(1, text(Role::Assistant, "second answer"));
    answer.parent_id = Some(second.id.clone());
    answer.at = 100;
    let mut stale =
        Context::message_with(1, text(Role::Assistant, "first failed"), StopReason::Failed);
    stale.parent_id = Some(first.id.clone());
    stale.at = 120;
    let snapshot = TaskSnapshot::new(fold(vec![spawn, first, second, answer, stale]));
    let node = snapshot.node(1).unwrap();
    let status = snapshot.status(node);
    assert_eq!(node.created_at(), 10);
    assert_eq!(status.started_at_ms, 80);
    assert_eq!(status.finished_at_ms, Some(100));
    assert_eq!(status.elapsed_ms, 20);
    assert_eq!(status.outcome, Some(Outcome::Succeeded));
    assert_eq!(node.task_result().output, Some(json!("second answer")));
}
