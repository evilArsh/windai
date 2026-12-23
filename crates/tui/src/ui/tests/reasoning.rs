use super::{
    Action, App, DOWN, DRAG, Dialog, UP, assert_edge, draw, key, line, mouse, present, running,
};
use crate::backend::{Current, Stream, Update, View};
use crate::ui::theme::{BG, SECONDARY_BG, SECONDARY_TEXT, SECONDARY_TITLE, SELECTED};
use agent::block::Block;
use agent::context::{Context, Kind, TurnId};
use agent::log::fold;
use agent::tree::{Plan, Step, Tree, event};
use ai::{Content, Message, Role};
use crossterm::event::KeyCode;
use std::sync::Arc;

fn reasoning(text: &str) -> Content {
    Content::Reasoning {
        content: text.into(),
        signature: None,
    }
}

fn streaming(app: &mut App, tree: &Tree, node: i64, text: &str) {
    let mut stream = Stream::default();
    stream
        .blocks
        .insert(0, Arc::new(Block::new(0, reasoning(text))));
    app.update(Update::Current(Current {
        id: "demo".into(),
        view: View {
            nodes: Arc::new(tree.nodes().cloned().collect()),
            live: [(node, stream)].into(),
        },
        ..Current::default()
    }));
}

#[test]
fn thinking_and_tools_keep_one_gap_and_their_click_targets_through_completion() {
    let mut app = App::default();
    let mut tree = running("Inspect", 0);
    let parts = vec![
        reasoning("First thought"),
        Content::new_tool_req("call", "read", Some("{}")),
        reasoning("Second thought"),
    ];
    let mut stream = Stream::default();
    for (index, part) in parts.iter().enumerate() {
        let id = index as i64;
        stream
            .blocks
            .insert(id, Arc::new(Block::new(id, part.clone())));
    }
    present(&mut app, &tree, None);
    app.current.view.live.insert(1, stream);
    let frame = draw(&mut app, 90, 36);
    let x = app.screen.main.x;
    let first = (0..36)
        .find(|&row| line(&frame, row).contains("▸ thinking"))
        .unwrap();
    let tool = first + 3;
    let last = tool + 4;
    for row in [first, tool, last] {
        assert_eq!(frame[(x, row)].symbol(), " ");
        assert_eq!(frame[(x + 1, row)].symbol(), "▸");
    }
    for gap in [first + 1, tool + 2] {
        assert_edge(&frame, x, gap, "▀", SECONDARY_BG);
        assert_edge(&frame, x, gap + 1, "▄", SECONDARY_BG);
        for row in [gap, gap + 1] {
            mouse(&mut app, DOWN, x + 1, row);
            mouse(&mut app, UP, x + 1, row);
        }
    }
    assert!(!app.main.dirty);
    mouse(&mut app, DOWN, x + 1, tool);
    let frame = draw(&mut app, 90, 36);
    assert!(line(&frame, tool).contains("▾ read"));
    let last = (tool..36)
        .find(|&row| line(&frame, row).contains("▸ thinking"))
        .unwrap();
    mouse(&mut app, DOWN, x + 1, last);
    let frame = draw(&mut app, 90, 36);
    assert!(line(&frame, last + 1).contains("Second thought"));
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(Role::Assistant, parts)),
        plan: Some(Plan {
            steps: vec![Step::Deny {
                call_id: "call".into(),
                reason: "denied".into(),
            }],
        }),
    });
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 90, 36);
    assert!(line(&frame, tool).contains("▾ read"));
    assert!(line(&frame, last).contains("▾ thinking"));
    mouse(&mut app, DOWN, x + 1, tool);
    let frame = draw(&mut app, 32, 36);
    assert!(line(&frame, tool).contains("▸ read"));
    assert!(line(&frame, tool + 4).contains("▾ thinking"));
    assert!(!app.main.pane.doc.text().contains("First thought"));
}

#[test]
fn reasoning_is_independent_per_block_and_remains_open_when_the_stream_finishes() {
    let mut app = App::default();
    let mut tree = running("Please reply", 0);
    streaming(&mut app, &tree, 1, "Idea");
    let screen = draw(&mut app, 100, 24);
    assert!(!app.main.pane.doc.text().contains("Idea"));
    let row = (0..24)
        .find(|&y| line(&screen, y).contains("▸ thinking"))
        .unwrap();
    let x = app.screen.main.x;
    assert_eq!(screen[(x, row)].symbol(), " ");
    assert_eq!(screen[(x + 1, row)].symbol(), "▸");
    assert_eq!(screen[(x + 3, row)].fg, SECONDARY_TITLE);
    assert_eq!(screen[(x, row)].bg, SECONDARY_BG);
    assert_edge(&screen, x, row - 1, "▄", SECONDARY_BG);
    assert_edge(&screen, x, row + 1, "▀", SECONDARY_BG);
    assert_eq!(screen[(x, row + 2)].bg, BG);
    mouse(&mut app, DOWN, x, row);
    let screen = draw(&mut app, 100, 24);
    assert!(line(&screen, row).contains("▾ thinking"));
    assert!(line(&screen, row + 1).contains("Idea"));
    assert_eq!(screen[(x + 3, row + 1)].fg, SECONDARY_TEXT);
    assert_eq!(screen[(x, row + 1)].bg, SECONDARY_BG);
    assert!(app.main.pane.doc.text().contains("Idea"));
    streaming(&mut app, &tree, 1, "Idea in progress");
    draw(&mut app, 100, 24);
    assert!(app.main.pane.doc.text().contains("Idea in progress"));
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![
                reasoning("Idea in progress, now complete"),
                Content::new_text("Final answer"),
                reasoning("Another thought"),
            ],
        )),
        plan: None,
    });
    present(&mut app, &tree, None);
    for width in [100, 33, 102] {
        draw(&mut app, width, 24);
        let text = app.main.pane.doc.text();
        assert!(text.contains("Idea in progress, now complete") && text.contains("Final answer"));
        assert!(!text.contains("Another thought"));
    }
    key(&mut app, KeyCode::F(5));
    draw(&mut app, 102, 24);
    let text = app.main.pane.doc.text();
    assert!(text.contains("Idea in progress, now complete") && text.contains("Another thought"));
}

#[test]
fn child_popup_can_expand_streamed_reasoning_and_keep_it_across_reopening() {
    let mut app = App::default();
    let mut tree = running("Start", 1);
    streaming(&mut app, &tree, 2, "Child reasoning");
    app.open(Dialog::Node(2));
    let screen = draw(&mut app, 100, 26);
    let row = (0..26)
        .find(|&y| line(&screen, y).contains("▸ thinking"))
        .unwrap();
    let x = app.popup.as_ref().unwrap().body.x;
    assert_eq!(screen[(x, row)].bg, SECONDARY_BG);
    mouse(&mut app, DOWN, x, row);
    let screen = draw(&mut app, 100, 26);
    assert_eq!(screen[(x, row + 1)].bg, SECONDARY_BG);
    assert!(
        app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .contains("Child reasoning")
    );
    tree.reduce(event::Event::Completed {
        job: 2,
        node: 2,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![reasoning("Child reasoning"), Content::new_text("Result")],
        )),
        plan: None,
    });
    present(&mut app, &tree, None);
    key(&mut app, KeyCode::Esc);
    app.open(Dialog::Node(2));
    draw(&mut app, 90, 26);
    assert!(
        app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .contains("Child reasoning")
    );
    key(&mut app, KeyCode::F(5));
    draw(&mut app, 90, 26);
    assert!(
        !app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .contains("Child reasoning")
    );
}

#[test]
fn restored_reasoning_starts_collapsed_and_toggling_never_changes_the_message() {
    let turn = TurnId::generate();
    let user = Context::new(
        1,
        turn.clone(),
        Kind::message(Message::new(
            Role::User,
            vec![Content::new_text("Question")],
        )),
    );
    let thought =
        "Restored reasoning includes a long paragraph that wraps and a blank line\n\nLast line";
    let content = vec![reasoning(thought), Content::new_text("Answer")];
    let assistant = Context::new(
        1,
        turn.clone(),
        Kind::message(Message::new(Role::Assistant, content.clone())),
    );
    let nodes = Arc::new(fold(vec![
        Context::new(
            1,
            turn,
            Kind::Spawn {
                parent: None,
                data: None,
            },
        ),
        user,
        assistant,
    ]));
    let mut app = App::default();
    app.update(Update::Current(Current {
        id: "restored".into(),
        view: View {
            nodes: nodes.clone(),
            ..View::default()
        },
        ..Current::default()
    }));
    draw(&mut app, 30, 24);
    assert!(!app.main.pane.doc.text().contains(thought));
    key(&mut app, KeyCode::F(5));
    let frame = draw(&mut app, 30, 24);
    let area = app.screen.main;
    let row = |text: &str| {
        (area.y..area.bottom())
            .find(|&y| line(&frame, y).contains(text))
            .unwrap()
    };
    let heading = row("▾ thinking");
    let answer = row("Answer");
    assert!(answer - heading >= 5);
    assert_edge(&frame, area.x, heading - 1, "▄", SECONDARY_BG);
    assert_edge(&frame, area.x, answer - 1, "▀", SECONDARY_BG);
    for y in heading..answer - 1 {
        assert_eq!(frame[(area.x, y)].bg, SECONDARY_BG);
        assert_eq!(frame[(area.right() - 2, y)].bg, SECONDARY_BG);
    }
    assert_eq!(frame[(area.x, answer)].bg, BG);
    mouse(&mut app, DOWN, area.x, heading + 1);
    mouse(&mut app, DRAG, area.right() - 2, answer - 1);
    assert_eq!(
        mouse(&mut app, UP, area.right() - 2, answer - 1),
        Action::Copy(thought.into())
    );
    let frame = draw(&mut app, 30, 24);
    assert_eq!(frame[(area.x, heading + 1)].bg, SECONDARY_BG);
    assert_eq!(frame[(area.x + 3, heading + 1)].bg, SELECTED.bg.unwrap());
    key(&mut app, KeyCode::F(5));
    let frame = draw(&mut app, 30, 24);
    assert!(line(&frame, heading + 2).contains("Answer"));
    assert_eq!(frame[(area.x, heading + 2)].bg, BG);
    assert_eq!(
        nodes[0]
            .contexts()
            .last_message()
            .and_then(Context::message_data)
            .unwrap()
            .content,
        content
    );
}

#[test]
fn toggling_one_reply_reuses_the_other_reasoning_headers_and_markdown() {
    use super::MARKDOWN_PARSES;
    let mut tree = running("One", 0);
    for job in 1..=2 {
        if job == 2 {
            tree.reduce(event::Event::Enqueue {
                config: None,
                node: None,
                input: Message::new(Role::User, vec![Content::new_text("Two")]),
            });
        }
        tree.reduce(event::Event::Completed {
            job,
            node: 1,
            result: Kind::message(Message::new(
                Role::Assistant,
                vec![
                    reasoning(&format!("Reasoning {job}")),
                    Content::new_text("**Body**"),
                ],
            )),
            plan: None,
        });
    }
    let mut app = App::default();
    present(&mut app, &tree, None);
    draw(&mut app, 100, 28);
    MARKDOWN_PARSES.set(0);
    key(&mut app, KeyCode::F(5));
    let frame = draw(&mut app, 100, 28);
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    let row = (0..28)
        .find(|&y| line(&frame, y).contains("▸ thinking"))
        .unwrap();
    let x = app.screen.main.x;
    mouse(&mut app, DOWN, x, row);
    draw(&mut app, 100, 28);
    assert_eq!(MARKDOWN_PARSES.get(), 2);
    let text = app.main.pane.doc.text();
    assert!(text.contains("Reasoning 1") && text.contains("Reasoning 2"));
}
