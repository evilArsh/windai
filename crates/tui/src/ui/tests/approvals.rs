use super::{App, DOWN, Dialog, draw, key, line, mouse, running};
use crate::backend::{Approval, ApprovalId, Current, Request, Update, View};
use crate::ui::{Action, InputContext};
use agent::context::{Kind, ModelId};
use agent::tools::{CallOptions, Mode, ToolId};
use agent::tree::event;
use agent::tree::{Plan, Spawn, Step};
use ai::{Content, Message, Role};
use crossterm::event::{Event, KeyCode};
use serde_json::json;
use std::sync::Arc;
use tools::BUILTIN_SOURCE;
use unicode_width::UnicodeWidthStr;

fn request_for(session: &str, spawn: Spawn) -> Arc<Approval> {
    Arc::new(Approval {
        id: ApprovalId {
            topic: "workspace".into(),
            session: session.into(),
            node: 3,
            call_id: "shared".into(),
        },
        at: 0,
        path: vec![1, 2],
        model: Some(ModelId {
            source: "demo".into(),
            name: "chat".into(),
        }),
        spawn,
    })
}

fn request(session: &str) -> Arc<Approval> {
    request_for(
        session,
        Spawn::new(
            ToolId::new("local", "demo", "fs", "edit"),
            "shared",
            json!({
                "path": "/tmp/demo",
                "nested": [{"api_key": "do-not-display"}],
                "headers": {"Authorization": "do-not-display"},
                "env": {"X": "do-not-display"}
            }),
            CallOptions {
                approval: true,
                mode: Mode::Background,
                ..Default::default()
            },
        )
        .unwrap(),
    )
}

fn update(app: &mut App, pending: &[Arc<Approval>]) {
    app.update(Update::Current(Current {
        id: "foreground".into(),
        approvals: pending.to_vec(),
        ..Current::default()
    }));
}

#[test]
fn approval_shows_model_input_and_inherited_history() {
    let spawn = Spawn::new(
        ToolId::model("other", "vision"),
        "shared",
        json!([
            Content::new_text("Describe the attachments"),
            Content::new_image("image-bytes"),
            Content::new_file_source("report.pdf"),
            Content::new_file("file-bytes", None),
            Content::new_audio("audio-bytes", "wav"),
        ]),
        CallOptions {
            approval: true,
            fork: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut app = App::default();
    update(&mut app, &[request_for("demo", spawn)]);
    let frame = draw(&mut app, 84, 24);
    let text = (0..24).map(|row| line(&frame, row)).collect::<String>();
    for part in [
        "Caller  demo/chat",
        "#3 · sync · Inherits history",
        "Target model  other/vision",
        "Arguments",
        "Describe the attachments",
        "Image",
        "report.pdf",
        "Attachment",
        "Audio",
    ] {
        assert!(text.contains(part), "missing {part} in {text}");
    }
    assert!(!text.contains("-bytes"));
    assert!(!text.contains("Call ID") && !text.contains("shared"));
}

#[test]
fn builtin_approval_shows_server_and_tool_with_json_arguments() {
    let spawn = Spawn::new(
        ToolId::new("guide", BUILTIN_SOURCE, "guide", "update"),
        "shared",
        json!({"name": "demo"}),
        CallOptions {
            approval: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut app = App::default();
    update(&mut app, &[request_for("demo", spawn)]);
    let frame = draw(&mut app, 84, 24);
    let text = (0..24).map(|row| line(&frame, row)).collect::<String>();
    assert!(text.contains("Tool  guide/update"));
    assert!(text.contains(r#""name": "demo""#));
    assert!(!text.contains("Inherits history"));
}

#[test]
fn background_approval_shows_the_model_that_dispatched_the_call() {
    let mut tree = running("first", 0);
    let approval = request("demo");
    let reply = |name: &str, content| {
        let mut result = Kind::message(Message::new(Role::Assistant, vec![content]));
        if let Kind::Message { model, .. } = &mut result {
            *model = Some(ModelId {
                source: "demo".into(),
                name: name.into(),
            });
        }
        result
    };
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: reply(
            "original",
            Content::new_tool_req("shared", "edit", Some("{}")),
        ),
        plan: Some(Plan {
            steps: vec![Step::Spawn(approval.spawn.clone())],
        }),
    });
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 2,
        result: reply("continuation", Content::new_text("waiting")),
        plan: None,
    });
    tree.reduce(event::Event::Enqueue {
        config: None,
        node: None,
        input: Message::new(Role::User, vec![Content::new_text("next")]),
    });
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 3,
        result: reply("latest", Content::new_text("done")),
        plan: None,
    });
    let view = View {
        nodes: Arc::new(tree.nodes().cloned().collect()),
        ..View::default()
    };
    let root = view.root().unwrap();
    let child = view.node(2).unwrap();
    assert_ne!(child.by_turn(), Some(root.turn_id()));
    assert_eq!(
        root.latest_model_reply().unwrap().model().unwrap().name,
        "latest"
    );
    let shown = view.approval("workspace", "demo", child).unwrap();
    assert_eq!(shown.model.unwrap().name, "original");
}

#[test]
fn queue_uses_the_originating_session_and_preserves_the_interrupted_popup_and_draft() {
    let mut app = App::default();
    update(&mut app, &[]);
    app.event(Event::Paste("saved draft".into()));
    app.open(Dialog::Help);
    key(&mut app, KeyCode::Char('/'));
    key(&mut app, KeyCode::Char('c'));
    let first = request("first");
    let second = request("second");
    let pending = [first.clone(), second.clone()];
    update(&mut app, &pending);
    let screen = draw(&mut app, 102, 27);
    let text = (0..27)
        .map(|row| line(&screen, row))
        .collect::<Vec<_>>()
        .join("\n");
    for part in [
        "Approval",
        "1/2",
        "first",
        "#1 Root → #2 Child",
        "demo/chat",
        "#3 · background",
        "Tool  demo/fs/edit",
        "/tmp/demo",
        "do-not-display",
    ] {
        assert!(text.contains(part), "missing {part} in {text}");
    }
    assert_eq!(app.event(Event::Paste("ignored".into())), Action::None);
    let (x, y) = (0..27)
        .find_map(|y| {
            let row = line(&screen, y);
            let (prefix, _) = row.split_once("Allow once")?;
            Some((prefix.width() as u16, y))
        })
        .unwrap();
    assert_eq!(mouse(&mut app, DOWN, x, y), Action::None);
    update(&mut app, &pending);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide {
            id: first.id.clone(),
            allow: true,
        })
    );
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    update(&mut app, &[second]);
    assert!(app.approvals.visible());
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    update(&mut app, &[]);
    assert!(!app.approvals.visible());
    assert!(matches!(
        app.popup.as_ref().map(|p| &p.kind),
        Some(Dialog::Help)
    ));
    assert_eq!(app.editor.value, "/c");
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.editor.value, "saved draft");
}

#[test]
fn escape_keeps_the_first_approval_and_restores_default_denial() {
    let mut app = App::default();
    let pending = [request("first"), request("second")];
    update(&mut app, &pending);
    let frame = draw(&mut app, 84, 24);
    let text = (0..24).map(|row| line(&frame, row)).collect::<String>();
    assert!(text.contains("Allow once") && text.contains("Deny"));
    assert!(!text.contains("Enter") && !text.contains("Esc"));
    let narrow = draw(&mut app, 20, 6);
    assert!(line(&narrow, 0).contains("Approval 1/2"));
    assert!(line(&narrow, 3).contains("Allow once"));
    assert!(line(&narrow, 4).contains("Deny"));
    key(&mut app, KeyCode::Left);
    assert_eq!(app.input_context(), InputContext::Confirmation);
    assert_eq!(app.event(Event::Paste("\n".into())), Action::None);
    key(&mut app, KeyCode::Esc);
    assert!(app.approvals.visible());
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide {
            id: pending[0].id.clone(),
            allow: false,
        })
    );
    update(&mut app, &pending[1..]);
    draw(&mut app, 84, 24);
    assert!(app.approvals.visible());
    key(&mut app, KeyCode::Left);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide {
            id: pending[1].id.clone(),
            allow: true,
        })
    );
}

#[test]
fn approval_retry_requires_its_own_failure() {
    let mut app = App::default();
    let pending = [request("first")];
    update(&mut app, &pending);
    draw(&mut app, 84, 24);
    key(&mut app, KeyCode::Left);
    assert!(matches!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide { allow: true, .. })
    ));
    app.update(Update::Notice("rescan failed".to_owned()));
    key(&mut app, KeyCode::Right);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
}

#[test]
fn approval_error_visible() {
    let mut app = App::default();
    update(&mut app, &[request("first")]);
    draw(&mut app, 84, 24);
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Enter);
    app.update(Update::ApprovalFailed(
        request("first").id.clone(),
        "approval failed".to_owned(),
    ));
    let frame = draw(&mut app, 84, 24);
    let text = (0..24)
        .map(|row| line(&frame, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("approval failed"),
        "missing approval error in frame\n{text}"
    );
}

#[test]
fn approval_cannot_be_submitted_twice_by_reopening() {
    let mut app = App::default();
    update(&mut app, &[request("first")]);
    draw(&mut app, 84, 24);
    key(&mut app, KeyCode::Left);
    assert!(matches!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide { allow: true, .. })
    ));
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::F(6));
    key(&mut app, KeyCode::Right);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
}

#[test]
fn hidden_approval_cannot_be_confirmed() {
    let mut app = App::default();
    update(&mut app, &[request("first")]);
    draw(&mut app, 84, 24);
    app.event(Event::Resize(19, 5));
    let small = draw(&mut app, 19, 5);
    assert!(line(&small, 0).contains("Terminal too small"));
    key(&mut app, KeyCode::Left);
    draw(&mut app, 19, 5);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
}

#[test]
fn approval_preserves_literal_model_input() {
    let raw = r#"{"task":"first","task":"second"}"#;
    let spawn = Spawn::new(
        ToolId::model("other", "vision"),
        "shared",
        json!([Content::new_text(raw)]),
        CallOptions {
            approval: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(spawn.input.content, vec![Content::new_text(raw)]);
    let mut app = App::default();
    update(&mut app, &[request_for("demo", spawn)]);
    let frame = draw(&mut app, 84, 24);
    let text = (0..24).map(|row| line(&frame, row)).collect::<String>();
    assert!(text.contains("second"));
    assert!(text.contains("first"), "missing part of model input");
}

#[test]
fn drawer_opens_from_bottom_and_ignores_input_until_visible() {
    use ratatui::{Terminal, backend::TestBackend};
    use std::time::{Duration, Instant};
    let mut app = App::default();
    let now = Instant::now();
    update(&mut app, &[request("demo")]);
    let mut terminal = Terminal::new(TestBackend::new(100, 36)).unwrap();
    let opening = terminal.draw(|f| app.draw_at(f, now)).unwrap();
    assert!(line(opening.buffer, 33).contains("Approval 1/1"));
    key(&mut app, KeyCode::Left);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert!(app.tick());
    let full = terminal
        .draw(|f| app.draw_at(f, now + Duration::from_secs(1)))
        .unwrap();
    let title = (12..33)
        .find(|&row| line(full.buffer, row).contains("Approval 1/1"))
        .unwrap();
    assert!(title < 26);
    assert!(line(full.buffer, 34).contains("Deny"));
    assert!(!line(full.buffer, 35).contains("Needs"));
    assert!(!app.approvals.animating());
    assert!(matches!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide { allow: false, .. })
    ));
}

#[test]
fn restoring_a_too_small_terminal_discards_the_previous_allow_selection() {
    let mut app = App::default();
    update(&mut app, &[request("demo")]);
    draw(&mut app, 84, 24);
    key(&mut app, KeyCode::Left);
    app.event(Event::Resize(19, 5));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    draw(&mut app, 19, 5);
    draw(&mut app, 84, 24);
    assert!(matches!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide { allow: false, .. })
    ));
}
