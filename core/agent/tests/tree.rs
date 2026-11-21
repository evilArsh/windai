use wind_agent::tool::{Catalog, Source, Spec};
use wind_agent::tree::event::{Effect, Event, TreeEvent};
use wind_agent::tree::{NodeId, Phase, Tree};
use wind_ai::{Content, Message, Role};

fn user(text: &str) -> Message {
    Message::new(Role::User, vec![Content::new_text(text)])
}

fn assistant(text: &str) -> Message {
    Message::new(Role::Assistant, vec![Content::new_text(text)])
}

fn spawn(tree: &mut Tree, catalog: &Catalog) -> NodeId {
    let effects = tree.reduce(
        Event::Spawn {
            parent: None,
            input: vec![Content::new_text("hello")],
            detached: false,
            route: None,
        },
        catalog,
    );
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. }))
    );
    let root = tree.root().unwrap();
    take_pending(tree, root);
    root
}

fn complete(tree: &mut Tree, catalog: &Catalog, node: NodeId) -> Vec<Effect> {
    let job = tree.node(node).unwrap().job.unwrap();
    tree.reduce(
        Event::Completed {
            node,
            job,
            result: assistant("done"),
        },
        catalog,
    )
}

/// 模拟 handler 的 launch: 取走 pending
fn take_pending(tree: &mut Tree, node: NodeId) {
    std::mem::take(&mut tree.node_mut(node).unwrap().pending);
}

fn sealed(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Publish(TreeEvent::Sealed { .. })))
}

fn route_catalog() -> Catalog {
    let mut catalog = Catalog::new();
    catalog
        .register(Spec {
            name: "worker".to_string(),
            description: None,
            parameters: None,
            source: Source::Route("worker_route".to_string()),
        })
        .unwrap();
    catalog
}

/// 父节点发起一次 route tool call, 返回被派生的子节点
fn dispatch_child(tree: &mut Tree, catalog: &Catalog, parent: NodeId) -> NodeId {
    let job = tree.node(parent).unwrap().job.unwrap();
    let call = Message::new(
        Role::Assistant,
        vec![Content::ToolCallReq {
            call_id: "call-1".to_string(),
            call_name: "worker".to_string(),
            call_arguments: Some("{}".to_string()),
        }],
    );
    let effects = tree.reduce(
        Event::Completed {
            node: parent,
            job,
            result: call,
        },
        catalog,
    );
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. }))
    );
    assert_eq!(tree.node(parent).unwrap().phase, Phase::Awaiting);
    tree.node(parent).unwrap().children[0]
}

#[test]
fn input_enqueued_while_running_starts_a_new_round() {
    let catalog = Catalog::new();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let first_job = tree.node(root).unwrap().job.unwrap();

    let effects = tree.reduce(
        Event::Enqueue {
            node: root,
            input: user("follow-up"),
        },
        &catalog,
    );
    assert!(effects.is_empty());
    assert_eq!(tree.node(root).unwrap().pending.len(), 1);

    let effects = complete(&mut tree, &catalog, root);
    assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
    let second_job = tree.node(root).unwrap().job.unwrap();
    assert_ne!(first_job, second_job);
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. }))
    );

    take_pending(&mut tree, root);
    let effects = complete(&mut tree, &catalog, root);
    assert_eq!(tree.node(root).unwrap().phase, Phase::Done);
    assert!(tree.node(root).unwrap().pending.is_empty());
    assert!(tree.is_quiescent());
    assert!(sealed(&effects));
}

#[test]
fn input_enqueued_after_done_reopens_the_node() {
    let catalog = Catalog::new();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let first_job = tree.node(root).unwrap().job.unwrap();

    let effects = complete(&mut tree, &catalog, root);
    assert_eq!(tree.node(root).unwrap().phase, Phase::Done);
    assert!(sealed(&effects));

    let effects = tree.reduce(
        Event::Enqueue {
            node: root,
            input: user("again"),
        },
        &catalog,
    );
    assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
    let job = tree.node(root).unwrap().job.unwrap();
    assert!(job > first_job);
    assert!(!tree.is_quiescent());
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. }))
    );
    assert_eq!(tree.node(root).unwrap().pending.len(), 1);
}

#[test]
fn abort_stops_the_job_and_the_task_report_finalizes() {
    let catalog = Catalog::new();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let job = tree.node(root).unwrap().job.unwrap();
    tree.reduce(
        Event::Enqueue {
            node: root,
            input: user("queued"),
        },
        &catalog,
    );

    let effects = tree.reduce(Event::Abort { node: root }, &catalog);
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Stop { node, job: stopped } if *node == root && *stopped == job
    )));
    assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
    assert!(tree.node(root).unwrap().pending.is_empty());
    assert!(!tree.is_quiescent());

    let effects = tree.reduce(
        Event::Aborted {
            node: root,
            job,
            result: assistant("aborted"),
        },
        &catalog,
    );
    assert_eq!(tree.node(root).unwrap().phase, Phase::Aborted);
    assert_eq!(tree.node(root).unwrap().result, Some(assistant("aborted")));
    assert!(tree.is_quiescent());
    assert!(sealed(&effects));
}

#[test]
fn failure_drops_pending_input_and_reports_the_error() {
    let catalog = Catalog::new();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let job = tree.node(root).unwrap().job.unwrap();
    tree.reduce(
        Event::Enqueue {
            node: root,
            input: user("queued"),
        },
        &catalog,
    );

    let effects = tree.reduce(
        Event::Failed {
            node: root,
            job: Some(job),
            error: "boom".to_string(),
        },
        &catalog,
    );
    assert_eq!(tree.node(root).unwrap().phase, Phase::Failed);
    assert!(tree.node(root).unwrap().pending.is_empty());
    assert!(tree.is_quiescent());
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Publish(TreeEvent::PhaseChanged {
            to: Phase::Failed,
            error: Some(error),
            ..
        }) if *error == "boom"
    )));
    assert!(sealed(&effects));
}

#[test]
fn launch_failure_wakes_the_parent() {
    let catalog = route_catalog();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let root_job = tree.node(root).unwrap().job.unwrap();
    let child = dispatch_child(&mut tree, &catalog, root);

    let effects = tree.reduce(
        Event::Failed {
            node: child,
            job: None,
            error: "launch failed".to_string(),
        },
        &catalog,
    );
    assert_eq!(tree.node(child).unwrap().phase, Phase::Failed);
    assert_eq!(tree.node(root).unwrap().pending.len(), 2);
    assert!(
        tree.node(root)
            .unwrap()
            .pending
            .iter()
            .any(|message| message == &assistant("launch failed"))
    );
    assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
    assert_ne!(tree.node(root).unwrap().job, Some(root_job));
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Publish(TreeEvent::PhaseChanged {
            node,
            to: Phase::Failed,
            error: Some(error),
        }) if *node == child && *error == "launch failed"
    )));
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { node } if *node == root))
    );
}

#[test]
fn aborting_a_child_wakes_the_parent() {
    let catalog = route_catalog();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let root_job = tree.node(root).unwrap().job.unwrap();
    let child = dispatch_child(&mut tree, &catalog, root);
    let child_job = tree.node(child).unwrap().job.unwrap();

    let effects = tree.reduce(Event::Abort { node: child }, &catalog);
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Stop { node, .. } if *node == child))
    );
    assert_eq!(tree.node(child).unwrap().phase, Phase::Running);

    tree.reduce(
        Event::Aborted {
            node: child,
            job: child_job,
            result: assistant("aborted"),
        },
        &catalog,
    );

    assert_eq!(tree.node(child).unwrap().phase, Phase::Aborted);
    assert_eq!(tree.node(root).unwrap().phase, Phase::Running);
    assert_ne!(tree.node(root).unwrap().job, Some(root_job));
    assert_eq!(tree.node(root).unwrap().pending.len(), 2);
}

#[test]
fn aborting_an_awaiting_parent_finalizes_without_a_task_report() {
    let catalog = route_catalog();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let child = dispatch_child(&mut tree, &catalog, root);
    let child_job = tree.node(child).unwrap().job.unwrap();

    let effects = tree.reduce(Event::Abort { node: root }, &catalog);
    assert_eq!(tree.node(root).unwrap().phase, Phase::Aborted);
    assert_eq!(tree.node(root).unwrap().result, Some(assistant("aborted")));
    assert!(tree.node(root).unwrap().pending.is_empty());
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Stop { node, .. } if *node == child))
    );

    let effects = tree.reduce(
        Event::Aborted {
            node: child,
            job: child_job,
            result: assistant("aborted"),
        },
        &catalog,
    );
    assert_eq!(tree.node(child).unwrap().phase, Phase::Aborted);
    assert!(tree.is_quiescent());
    assert!(sealed(&effects));
}

#[test]
fn recovered_running_node_gets_an_aborted_result() {
    let catalog = Catalog::new();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    tree.node_mut(root).unwrap().job = None;

    let effects = tree.reduce(Event::Recovered { node: root }, &catalog);
    assert_eq!(tree.node(root).unwrap().phase, Phase::Aborted);
    assert_eq!(tree.node(root).unwrap().result, Some(assistant("aborted")));
    assert!(tree.is_quiescent());
    assert!(sealed(&effects));
}

#[test]
fn done_event_carries_the_final_message() {
    let catalog = Catalog::new();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);

    let effects = complete(&mut tree, &catalog, root);

    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Publish(TreeEvent::Done { node, content })
            if *node == root && content == &assistant("done")
    )));
}

#[test]
fn failure_does_not_emit_done() {
    let catalog = Catalog::new();
    let mut tree = Tree::new();
    let root = spawn(&mut tree, &catalog);
    let job = tree.node(root).unwrap().job.unwrap();

    let effects = tree.reduce(
        Event::Failed {
            node: root,
            job: Some(job),
            error: "boom".to_string(),
        },
        &catalog,
    );

    assert_eq!(tree.node(root).unwrap().phase, Phase::Failed);
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Publish(TreeEvent::Done { .. })))
    );
}
