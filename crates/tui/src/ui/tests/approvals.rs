use super::{App, DOWN, Dialog, draw, key, line, mouse};
use crate::backend::{Approval, ApprovalId, Current, Request, Update};
use crate::ui::Action;
use agent::context::ModelId;
use agent::tools::{CallOptions, Mode};
use agent::tree::{Spawn, SpawnTarget};
use crossterm::event::{Event, KeyCode};
use serde_json::json;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

fn request(session: &str) -> Arc<Approval> {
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
        spawn: Spawn {
            tool: "edit".into(),
            options: CallOptions {
                approval: true,
                mode: Mode::Background,
                ..Default::default()
            },
            target: SpawnTarget::Tool {
                call_id: "shared".into(),
                params: Some(json!({
                    "path": "/tmp/demo",
                    "nested": [{"api_key": "do-not-display"}],
                    "headers": {"Authorization": "do-not-display"},
                    "env": {"X": "do-not-display"}
                })),
            },
        },
    })
}

fn update(app: &mut App, pending: &[Arc<Approval>]) {
    app.update(Update::Current(Current {
        id: "foreground".into(),
        approvals: pending.to_vec(),
        ..Current::default()
    }));
}

#[test]
fn queue_uses_the_originating_session_and_preserves_the_interrupted_popup_and_draft() {
    let mut app = App::default();
    update(&mut app, &[]);
    app.event(Event::Paste("保存草稿".into()));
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
        "待审批",
        "1 / 2",
        "first",
        "#1 主模型 → #2 子模型",
        "demo/chat",
        "#3",
        "后台",
        "edit",
        "/tmp/demo",
        "[redacted]",
    ] {
        assert!(text.contains(part), "missing {part} in {text}");
    }
    assert!(!text.contains("do-not-display"));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.event(Event::Paste("ignored".into())), Action::None);
    let (x, y) = (0..27)
        .find_map(|y| {
            let row = line(&screen, y);
            let (prefix, _) = row.split_once("允许本次")?;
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
    assert_eq!(app.editor.value, "保存草稿");
}

#[test]
fn deferring_one_approval_allows_the_next_and_does_not_reopen_on_each_refresh() {
    let mut app = App::default();
    let pending = [request("first"), request("second")];
    update(&mut app, &pending);
    let frame = draw(&mut app, 84, 24);
    let text = (0..24).map(|row| line(&frame, row)).collect::<String>();
    assert!(text.contains("允许本次") && text.contains("拒绝"));
    assert!(!text.contains("Enter") && !text.contains("Esc"));
    draw(&mut app, 20, 6);
    key(&mut app, KeyCode::Esc);
    assert!(app.approvals.visible());
    key(&mut app, KeyCode::Right);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide {
            id: pending[1].id.clone(),
            allow: false,
        })
    );
    update(&mut app, &pending[..1]);
    assert!(!app.approvals.visible());
    key(&mut app, KeyCode::F(6));
    assert!(app.approvals.visible());
    key(&mut app, KeyCode::Left);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide {
            id: pending[0].id.clone(),
            allow: true,
        })
    );
}
