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

use agent::context::{Contexts, StopReason};
use agent::log::fold;
use agent::tree::event::{Effect, Event};
use agent::tree::{ModelRun, NodeId, Phase, Plan, Spawn, Step, ToolCall, Tree};
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use tokio::sync::broadcast;

fn text(role: Role, value: &str) -> Message {
    Message::new(role, vec![Content::new_text(value)])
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
                Some(Effect::Select { node }) => effects.extend(self.tree.reduce(Event::Select {
                    node,
                    tool: "selected".into(),
                })),
                Some(Effect::Record(context)) => {
                    if let Some(log) = &mut self.log
                        && let Err(error) = log.append(&context)
                    {
                        failures.push_back(Event::RecordFailed {
                            context,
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
            node,
            job,
            result,
            plan,
        });
    }
    fn call(&mut self, spawn: Spawn) {
        self.complete(
            1,
            Message::new(
                Role::Assistant,
                vec![Content::new_tool_req("call", "tool", None::<String>)],
            ),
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
                _ => assert!(entry.parent_id.is_none()),
            }
        }
        let restored = Tree::restore(fold(records), broadcast::channel(2).0);
        assert_eq!(restored.all_node_ids(), self.tree.all_node_ids());
        assert!(restored.is_quiescent());
        for live in self.tree.nodes() {
            let node = restored.node(live.id()).unwrap();
            assert_eq!(node.phase(), live.phase());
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
    Spawn::ToolCall(ToolCall {
        tool: "tool".into(),
        call_id: "call".into(),
        call_params: Some(json!({})),
        detached,
        fork,
        suspended: false,
    })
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
    assert_eq!(
        s.records()
            .iter()
            .filter(|entry| matches!(entry.data, Kind::Prompt { .. }))
            .count(),
        3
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
fn model_result_uses_the_parent_anchor_on_delivery() {
    let mut s = Session::new();
    s.enqueue("parent");
    s.call(Spawn::ModelRun(ModelRun {
        call_id: Some("call".into()),
        input: vec![Content::new_text("child")],
        ..Default::default()
    }));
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
    let legacy = Context {
        data: Kind::Message {
            data: message.clone(),
            stop_reason: StopReason::End,
        },
        ..system
    };
    let mut prompt = Context::prompt(1, text(Role::System, "system prompt")).unwrap();
    prompt.parent_id = Some("unknown".into());
    let mut reply = Context::message(1, text(Role::Assistant, "orphan"));
    reply.parent_id = Some(legacy.id.clone());
    let nodes = fold(vec![Context::spawn(1, None, None), legacy, prompt, reply]);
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
    let response = |id: &str| {
        let mut entry = Context::message(2, text(Role::Assistant, "response"));
        entry.parent_id = Some(id.into());
        entry
    };
    let nodes = fold(vec![
        Context::spawn(3, Some(1), None),
        Context::spawn(1, None, None),
        Context::spawn(2, Some(1), None),
        prompt.clone(),
        response(&prompt.id),
        response(&user.id),
        user.clone(),
        response(&user.id),
    ]);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].contexts().len(), 1);
    assert_eq!(nodes[1].contexts().len(), 1);
    assert_eq!(nodes[1].phase(), Phase::Done);
    let mut projection = Contexts::default();
    assert!(!projection.push(prompt));
    assert!(!projection.push(Context::message(1, text(Role::Assistant, "unanchored"))));
    assert!(Context::prompt(1, text(Role::Tool, "invalid")).is_none());
}

#[test]
fn selection_reenters_the_prepared_round_and_leaves_new_input_pending() {
    let mut tree = Tree::new(broadcast::channel(8).0);
    let enqueue = |value| Event::Enqueue {
        node: None,
        input: text(Role::User, value),
    };
    let effects = tree.reduce(enqueue("first"));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Select { node: 1 }))
    );
    assert!(tree.reduce(enqueue("later")).is_empty());
    let select = || Event::Select {
        node: 1,
        tool: "model".into(),
    };
    assert!(matches!(
        tree.reduce(select()).as_slice(),
        [Effect::Launch { .. }]
    ));
    let root = tree.node(1).unwrap();
    assert_eq!(root.pending().len(), 1);
    assert_eq!(root.contexts().messages(), [text(Role::User, "first")]);
    assert!(tree.reduce(select()).is_empty());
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
    let mut spawn = tool(true, false);
    if let Spawn::ToolCall(call) = &mut spawn {
        call.suspended = true;
    }
    s.call(spawn);
    s.complete(1, text(Role::Assistant, "started"), None);
    s.enqueue("second");
    s.apply(Event::Approve {
        node: 2,
        call_id: "call".into(),
    });
    s.complete(2, text(Role::Assistant, "result"), None);
    s.complete(1, text(Role::Assistant, "second done"), None);
    s.complete(1, text(Role::Assistant, "all done"), None);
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
    s.call(Spawn::ModelRun(ModelRun {
        tool: "model".into(),
        call_id: Some("call".into()),
        input: vec![Content::new_text("child")],
        fork: true,
        ..Default::default()
    }));
    let fork = s
        .records()
        .into_iter()
        .find(|e| matches!(e.data, Kind::Fork { .. }))
        .unwrap();
    s.apply(Event::RecordFailed {
        context: fork,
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
