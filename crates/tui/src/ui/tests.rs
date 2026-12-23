mod approvals;
mod management;
mod models;
mod reasoning;

use super::command::Command;
use super::dialog::Dialog;
use super::theme::{
    BG, CORAL, GOLD, LINE, MINT, MUTED, ORANGE, RED, SECONDARY_BG, SECONDARY_TEXT, SECONDARY_TITLE,
    SELECTED, SKY, SURFACE, TEXT, USER_BG,
};
use super::{Action, App, REASONS, Reason};
use crate::backend::{Catalog, Current, Refresh, Request, Resource, Stream, Update, View};
use crate::logging::Entry;
use agent::block::Block;
use agent::context::{Context, Kind, ModelId, TurnId};
use agent::log::fold;
use agent::router::Router;
use agent::tools::ToolId;
use agent::tree::event;
use agent::tree::{Plan, Spawn, Step, Tree};
use ai::{AdapterType, Content, Message, Role, Usage};
use chrono::NaiveTime;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::style::Colored;
use module::ModPackage;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use serde_json::{Value, json};
use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use topic::ModelInfo;
use tracing::Level;
use tracing::level_filters::LevelFilter;
use unicode_width::UnicodeWidthStr;

const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

thread_local! {
    pub(super) static MARKDOWN_PARSES: Cell<usize> = const { Cell::new(0) };
    pub(super) static ROW_RENDERS: Cell<usize> = const { Cell::new(0) };
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| app.draw_at(frame, Instant::now() + Duration::from_millis(300)))
        .unwrap()
        .buffer
        .clone()
}

fn line(buffer: &Buffer, row: u16) -> String {
    let mut text = String::new();
    let mut x = 0;
    while x < buffer.area.width {
        let symbol = buffer[(x, row)].symbol();
        text.push_str(symbol);
        x += symbol.width().max(1) as u16;
    }
    text
}

fn assert_edge(buffer: &Buffer, x: u16, y: u16, symbol: &str, color: Color) {
    let cell = &buffer[(x, y)];
    assert_eq!(cell.bg, BG);
    if Colored::ansi_color_disabled_memoized() {
        assert_eq!(cell.symbol(), " ");
    } else {
        assert_eq!(cell.symbol(), symbol);
        assert_eq!(cell.fg, color);
    }
}

fn key(app: &mut App, code: KeyCode) -> Action {
    app.event(Event::Key(code.into()))
}

fn ctrl(app: &mut App, c: char) -> Action {
    app.event(Event::Key(KeyEvent::new(
        KeyCode::Char(c),
        KeyModifiers::CONTROL,
    )))
}

fn command(app: &mut App, text: &str) -> Action {
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
    key(app, KeyCode::Enter)
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) -> Action {
    app.event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
}

fn running(text: &str, children: i64) -> Tree {
    let mut tree = Tree::new(broadcast::channel(64).0, Arc::new(Router::new()));
    tree.reduce(event::Event::Enqueue {
        config: None,
        node: None,
        input: Message::new(Role::User, vec![Content::new_text(text)]),
    });
    if children > 0 {
        let steps = (0..children)
            .map(|i| {
                Step::Spawn(
                    Spawn::new(
                        ToolId::model("demo", &format!("child{i}")),
                        format!("call{i}"),
                        json!([Content::new_text("child task")]),
                        Default::default(),
                    )
                    .unwrap(),
                )
            })
            .collect();
        tree.reduce(event::Event::Completed {
            job: 1,
            node: 1,
            result: Kind::message(Message::new(
                Role::Assistant,
                vec![Content::new_text("root waiting")],
            )),
            plan: Some(Plan { steps }),
        });
    }
    tree
}

fn present(app: &mut App, tree: &Tree, partial: Option<(i64, &str)>) {
    let mut view = View {
        nodes: Arc::new(tree.nodes().cloned().collect()),
        ..View::default()
    };
    if let Some((id, text)) = partial {
        let mut stream = Stream::default();
        stream
            .blocks
            .insert(0, Arc::new(Block::new(0, Content::new_text(text))));
        view.live.insert(id, stream);
    }
    app.update(Update::Current(Current {
        id: "demo".into(),
        approvals: view
            .nodes
            .iter()
            .filter_map(|n| view.approval("test", "demo", n).map(Arc::new))
            .collect(),
        view,
        ..Current::default()
    }));
}

#[test]
fn usage_bar_and_cache_details_match_reported_tokens() {
    let mut app = App::default();
    let mut tree = running("task", 0);
    let id = ModelId {
        source: "demo".into(),
        name: "chat".into(),
    };
    app.catalog.snapshot.models.push(ModelInfo {
        provider: "test_host".into(),
        id: id.clone(),
        enabled: true,
        available: true,
        unavailable_reason: None,
        description: String::new(),
        adapter: AdapterType::OpenAICompletion,
        context_window: Some("1m".into()),
    });
    let mut answer = Message::new(Role::Assistant, vec![Content::new_text("answer")]);
    answer.meta.usage = Some(Usage {
        input_tokens: 91_915,
        output_tokens: 1_958,
        cached_input_tokens: Some(89_088),
        cache_write_tokens: Some(100),
    });
    let mut result = Kind::message(answer);
    if let Kind::Message { model, adapter, .. } = &mut result {
        *model = Some(id);
        *adapter = Some(AdapterType::OpenAICompletion);
    }
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result,
        plan: None,
    });
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 88, 24);
    let bar = line(&frame, app.screen.usage.y);
    assert_eq!(
        bar.trim_end(),
        "  [▴ Models] medium ↑91.9k ↓2k │ 9%/1m │ ⛁ 93.9k"
    );
    assert_eq!(app.main.pane.doc.text().matches('↑').count(), 0);
    command(&mut app, "/usage");
    draw(&mut app, 88, 24);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    for value in [
        "Total  93873",
        "Cache hit rate  96.9%",
        "Uncached input  2827",
        "⚡  4.8K",
        "Context left ~906127",
    ] {
        assert!(text.contains(value), "{value} missing from {text}");
    }
}

#[test]
fn usage_sums_root_replies_but_context_uses_one_request() {
    let id = ModelId {
        source: "demo".into(),
        name: "chat".into(),
    };
    let mut catalog = Catalog::default();
    catalog.snapshot.models.push(ModelInfo {
        provider: "test_host".into(),
        unavailable_reason: None,
        id: id.clone(),
        enabled: true,
        available: true,
        description: String::new(),
        adapter: AdapterType::OpenAICompletion,
        context_window: Some("100Kb".into()),
    });
    let turn = |node, usage| {
        let question = Context::new(
            node,
            TurnId::generate(),
            Kind::message(Message::new(Role::User, vec![Content::new_text("task")])),
        );
        let mut answer = Message::new(Role::Assistant, vec![Content::new_text("answer")]);
        answer.meta.usage = usage;
        let mut entry = Context::new(node, question.turn_id.clone(), Kind::message(answer));
        if let Kind::Message { model, adapter, .. } = &mut entry.data {
            *model = Some(id.clone());
            *adapter = Some(AdapterType::OpenAICompletion);
        }
        [question, entry]
    };
    let previous = Usage {
        input_tokens: 8000,
        output_tokens: 500,
        cached_input_tokens: Some(1000),
        ..Default::default()
    };
    let latest = Usage {
        input_tokens: 10000,
        output_tokens: 1000,
        cached_input_tokens: Some(8000),
        cache_write_tokens: Some(100),
    };
    let mut log = vec![Context::new(
        1,
        TurnId::generate(),
        Kind::Spawn {
            parent: None,
            data: None,
        },
    )];
    log.extend(turn(1, Some(previous)));
    log.extend(turn(1, Some(latest)));
    log.push(Context::new(
        2,
        TurnId::generate(),
        Kind::Spawn {
            parent: Some(1),
            data: None,
        },
    ));
    log.extend(turn(2, Some(previous)));
    let snapshot = |log| {
        Update::Current(Current {
            id: "test".into(),
            view: View {
                nodes: Arc::new(fold(log)),
                ..View::default()
            },
            ..Current::default()
        })
    };
    let mut app = App::default();
    app.update(snapshot(log.clone()));
    let frame = draw(&mut app, 100, 28);
    let hit = app.screen.usage;
    assert_eq!(hit.y + 1, app.screen.input_box.y);
    let bar = line(&frame, hit.y);
    assert_eq!(
        bar.trim_end(),
        "  [▴ Models] medium ↑18k ↓1.5k │ ⚡ 10.5K │ ⛁ 19.5k"
    );
    let icon = &frame[(hit.x, hit.y)];
    assert_eq!(icon.symbol(), "⛁");
    assert_eq!(icon.fg, MINT);
    assert!(!icon.modifier.contains(Modifier::UNDERLINED));
    let unit = &frame[(hit.right() - 1, hit.y)];
    assert_eq!(unit.symbol(), "k");
    assert_eq!(unit.fg, icon.fg);
    assert!(unit.modifier.contains(Modifier::UNDERLINED));
    mouse(&mut app, DOWN, hit.x, hit.y);
    draw(&mut app, 100, 28);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    for value in [
        "Total  19500",
        "Cache hit rate  50.0%",
        "Uncached input  9000",
        "Cached input  9000",
        "Output  1500",
        "⚡  10.5K",
    ] {
        assert!(text.contains(value), "{value} missing from {text}");
    }
    assert!(text.contains("Child models  ↑8000 ↓500"));
    assert!(!text.contains("Last request") && !text.contains("This request"));
    assert!(!app.main.pane.doc.text().contains('↑'));
    key(&mut app, KeyCode::Esc);
    app.update(Update::Resources(catalog, Refresh::Sync));
    let frame = draw(&mut app, 100, 28);
    let bar = line(&frame, app.screen.usage.y);
    assert!(bar.contains("↑18k ↓1.5k │ 11%/100k │ ⛁ 19.5k"), "{bar}");
    let width = bar.trim_end().width() as u16;
    let compact = draw(&mut app, width, 10);
    let bar = line(&compact, app.screen.usage.y);
    assert!(bar.contains("11%/100k │ 19.5k"), "{bar}");
    let narrow = draw(&mut app, 20, 10);
    let hit = app.screen.usage;
    assert_eq!(narrow[(hit.x, hit.y)].symbol(), "1");
    assert!(line(&narrow, hit.y).contains("19.5k"));
    command(&mut app, "/usage");
    draw(&mut app, 100, 28);
    assert!(
        app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .contains("Context left ~89000 / 100000")
    );

    log.extend(turn(1, None));
    app.update(snapshot(log.clone()));
    draw(&mut app, 100, 28);
    assert!(!app.screen.usage.is_empty());
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(text.contains("Total  19500") && !text.contains("Context left"));
    log.extend(turn(
        1,
        Some(Usage {
            cached_input_tokens: None,
            ..latest
        }),
    ));
    app.update(snapshot(log));
    draw(&mut app, 100, 28);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(
        text.contains("Total  30500")
            && text.contains("Cache hit rate  —")
            && text.contains("⚡  —")
    );
}

#[test]
fn unmatched_slash_text_is_sent_as_a_message() {
    let mut app = App::default();
    for text in [
        "/tmp/input.rs",
        "/help me with this",
        "/中文消息",
        "/usr/bin/env\ncheck this",
    ] {
        app.event(Event::Paste(text.into()));
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            Action::Request(Request::Send(text.into()))
        );
        assert!(app.editor.value.is_empty());
        assert!(app.notice.is_none());
    }
    assert_eq!(
        command(&mut app, "/unknown"),
        Action::Request(Request::Send("/unknown".into()))
    );
}

#[test]
fn slash_text_at_the_start_of_a_draft_is_inserted_in_place() {
    let mut app = App::default();
    for paste in [true, false] {
        app.event(Event::Paste(" is missing".into()));
        ctrl(&mut app, 'a');
        if paste {
            app.event(Event::Paste("/tmp/example".into()));
        } else {
            for c in "/tmp/example".chars() {
                key(&mut app, KeyCode::Char(c));
            }
        }
        assert_eq!(app.editor.value, "/tmp/example is missing");
        assert!(app.draft.is_none());
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            Action::Request(Request::Send("/tmp/example is missing".into()))
        );
    }
}

#[test]
fn enter_executes_the_highlighted_command_and_tab_only_completes_it() {
    let mut app = App::default();
    app.event(Event::Paste("/q".into()));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::Quit);
    app.event(Event::Paste("/re".into()));
    key(&mut app, KeyCode::Down);
    assert_eq!(key(&mut app, KeyCode::Tab), Action::None);
    assert_eq!(app.editor.value, "/reload");
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Reload)
    );
    app.event(Event::Paste("/n".into()));
    let frame = draw(&mut app, 90, 25);
    let menu = app.screen.menu;
    assert!(line(&frame, menu.y + 1).contains("Ctrl+L"));
    assert_eq!(
        mouse(&mut app, DOWN, menu.x + 3, menu.y + 1),
        Action::Request(Request::New)
    );
    app.update(Update::Switched(Ok(Current::default())));
    app.event(Event::Paste("Hello\ntask".into()));
    assert_eq!(ctrl(&mut app, 'l'), Action::Request(Request::New));
    app.event(Event::Paste("ignored".into()));
    app.update(Update::Current(Current::default()));
    assert_eq!(key(&mut app, KeyCode::Esc), Action::None);
    assert_eq!(key(&mut app, KeyCode::Backspace), Action::None);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    app.update(Update::Switched(Err("failed".into())));
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Send("Hello\ntask".into()))
    );
}

#[test]
fn command_shortcuts_only_appear_at_the_right_edge_of_the_menu() {
    let mut app = App::default();
    app.logs.level = LevelFilter::OFF;
    let frame = draw(&mut app, 120, 32);
    let screen = (0..32).map(|y| line(&frame, y)).collect::<String>();
    assert!(screen.contains("No Mods") && !screen.contains("Logs"));
    for command in Command::MAIN {
        assert!(!screen.contains(command.name().as_ref()));
        let (_, shortcut) = command.description(false);
        assert!(shortcut.is_empty() || !screen.contains(shortcut));
    }
    assert!(!screen.contains("Show commands") && !screen.contains("Enter"));
    assert!(!line(&frame, app.screen.input_box.y).contains("task"));
    assert_eq!(app.screen.input_box.bottom(), frame.area.bottom());
    key(&mut app, KeyCode::Char('/'));
    let frame = draw(&mut app, 120, 32);
    let menu = app.screen.menu;
    for (y, command) in (menu.y + 1..menu.bottom() - 1).zip(Command::MAIN) {
        let row = line(&frame, y);
        let (description, shortcut) = command.description(false);
        assert!(row.contains(command.name().as_ref()) && row.contains(description));
        if shortcut.is_empty() {
            assert_eq!(frame[(menu.right() - 3, y)].symbol(), " ");
        } else {
            let (before, _) = row.rsplit_once(shortcut).unwrap();
            assert_eq!(
                before.width() + shortcut.width(),
                usize::from(menu.right() - 2)
            );
        }
    }
    let shortcut = (menu.right() - 3, menu.y + 1);
    assert_eq!(frame[shortcut].bg, SURFACE);
    mouse(&mut app, DOWN, shortcut.0, shortcut.1);
    assert!(matches!(app.popup.unwrap().kind, Dialog::Help));
}

#[test]
fn command_descriptions_and_shortcuts_fit_in_forty_columns() {
    for prefix in ["/", "/loglevel "] {
        let mut app = App::default();
        app.event(Event::Paste(prefix.into()));
        for command in app.editor.commands() {
            let frame = draw(&mut app, 40, 16);
            let row = app
                .screen
                .menu
                .rows()
                .map(|r| line(&frame, r.y))
                .find(|row| row.contains('›'))
                .unwrap();
            let (description, shortcut) = command.description(false);
            for part in [command.name().as_ref(), description, shortcut] {
                assert!(row.contains(part), "missing {part} in {row}");
            }
            key(&mut app, KeyCode::Down);
        }
    }
}

#[test]
fn resource_sync_is_quiet_and_reload_reports_the_scan_result() {
    let mut app = App::default();
    app.current.id = "active".into();
    app.update(Update::Resources(Catalog::default(), Refresh::Sync));
    assert!(app.notice.is_none());
    app.update(Update::Resources(Catalog::default(), Refresh::Reload));
    assert_eq!(app.notice.take().unwrap().text, "Reloaded");

    let invalid = || {
        let mut catalog = Catalog::default();
        catalog
            .snapshot
            .diagnostics
            .push(module::ResourceDiagnostic {
                mod_name: "demo".to_owned(),
                resource_type: "manifest".into(),
                path: "demo/mod.json".into(),
                reason: "bad manifest".into(),
            });
        catalog
    };
    app.update(Update::Resources(invalid(), Refresh::Sync));
    assert_eq!(app.notice.take().unwrap().text, "Failed to load Mods");
    app.update(Update::Resources(invalid(), Refresh::Sync));
    assert!(app.notice.is_none());
    app.update(Update::Resources(invalid(), Refresh::Reload));
    assert_eq!(app.notice.take().unwrap().text, "Failed to load Mods");
}

#[test]
fn empty_lists_and_editors_leave_shortcuts_in_help() {
    let mut app = App::default();
    for (code, heading) in [
        (KeyCode::F(2), "No Mods"),
        (KeyCode::Tab, "No models"),
        (KeyCode::Char('d'), "No scan errors"),
        (KeyCode::Esc, "No Mods"),
        (KeyCode::Char('n'), "New Mod"),
    ] {
        key(&mut app, code);
        let frame = draw(&mut app, 100, 32);
        let screen = (0..32).map(|y| line(&frame, y)).collect::<String>();
        assert!(screen.contains(heading), "missing {heading}");
        for hint in ["Tab", "Enter", "Esc", "F1", "F4", "Ctrl+", "View logs"] {
            assert!(!screen.contains(hint), "unexpected {hint}");
        }
    }
}

#[test]
fn command_menu_leaves_the_conversation_visible_and_supports_paging_and_narrow_keys() {
    let mut app = App::default();
    present(&mut app, &running("Earlier", 0), None);
    key(&mut app, KeyCode::Char('/'));
    let frame = draw(&mut app, 110, 30);
    assert_eq!(app.screen.menu.width, app.screen.input_box.width);
    assert!(app.screen.menu.height <= 15);
    assert!(line(&frame, app.screen.main.y + 1).contains("Earlier"));
    let page = app.screen.menu.height - 2;
    key(&mut app, KeyCode::PageDown);
    assert_eq!(app.editor.choice, usize::from(page));
    key(&mut app, KeyCode::PageUp);
    assert_eq!(app.editor.choice, 0);
    let frame = draw(&mut app, 20, 12);
    let help = line(&frame, app.screen.menu.y + 1);
    assert!(help.contains("/help") && help.contains("F1"));
    for (prefix, name, shortcut) in [
        ("e", "/efforts", "Shift+Tab"),
        ("s", "/sidebar", "F7"),
        ("n", "/new", "Ctrl+L"),
        ("q", "/quit", "Ctrl+D"),
        ("ca", "/cancel", "Esc"),
        ("co", "/context", "F3"),
    ] {
        app.event(Event::Paste(prefix.into()));
        let frame = draw(&mut app, 20, 12);
        let row = line(&frame, app.screen.menu.y + 1);
        assert!(row.contains(name) && row.contains(shortcut), "{row}");
        for _ in prefix.chars() {
            key(&mut app, KeyCode::Backspace);
        }
    }
    key(&mut app, KeyCode::F(1));
    draw(&mut app, 110, 30);
    assert!(app.screen.menu.is_empty());
}

#[test]
fn a_question_mark_opens_help_only_at_an_empty_prompt() {
    let mut app = App::default();
    let question = || Event::Key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT));
    assert_eq!(app.event(question()), Action::None);
    assert!(matches!(app.popup.as_ref().unwrap().kind, Dialog::Help));
    assert!(app.editor.value.is_empty());
    key(&mut app, KeyCode::Esc);
    app.event(Event::Paste("why".into()));
    app.event(question());
    assert_eq!(app.editor.value, "why?");
    assert!(app.popup.is_none());
    app.open(Dialog::Sessions(vec![]));
    app.event(question());
    assert_eq!(app.popup.as_ref().unwrap().filter.value, "?");
}

#[test]
fn help_lists_the_same_commands_as_the_menu_and_explains_stopping() {
    let mut app = App::default();
    command(&mut app, "/help");
    draw(&mut app, 100, 32);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    for command in Command::MAIN {
        assert!(
            text.contains(command.name().as_ref()),
            "missing help for {command:?}"
        );
        assert!(text.contains(command.description(false).1));
    }
    assert!(text.contains("2 seconds") && text.contains("force quit"));
    assert!(text.contains("Deny by default") && !text.contains("Esc to defer"));
    assert!(text.contains("Shift+Enter") && text.contains("Ctrl+A"));
    for key in ["Ctrl+N", "Ctrl+S", "F1", "D / R", "null", "← →", "/close"] {
        assert!(text.contains(key), "missing {key} in help");
    }
    assert!(!text.contains("/deny") && !text.contains("/approve "));
    assert!(text.contains("Shift+Tab"));
    assert!(text.contains("⚡  Tokens used = input + output − cache reads"));
    assert!(text.contains("⛁  Total tokens = input + output"));
    let help = crate::app::TuiTools.help();
    assert!(help.contains("Shift+Tab") && help.contains("/login"));
    assert!(!help.contains("/open") && !help.contains("/tools"));
}

#[test]
fn slash_commands_open_the_same_panels_as_function_keys() {
    let mut app = App::default();
    command(&mut app, "/help");
    assert!(matches!(
        app.popup.as_ref().map(|p| &p.kind),
        Some(Dialog::Help)
    ));
    key(&mut app, KeyCode::Esc);
    command(&mut app, "/mods");
    assert!(matches!(
        app.popup.as_ref().map(|p| &p.kind),
        Some(Dialog::Manage)
    ));
    key(&mut app, KeyCode::Esc);
    command(&mut app, "/context");
    assert!(app.details);
    key(&mut app, KeyCode::F(3));
    assert!(!app.details);
    command(&mut app, "/logs");
    assert!(matches!(
        app.popup.as_ref().map(|p| &p.kind),
        Some(Dialog::Logs(_))
    ));
}

#[test]
fn clicking_or_selecting_outside_the_input_keeps_the_ime_cursor_on_the_draft() {
    let mut app = App::default();
    present(&mut app, &running("text", 1), None);
    key(&mut app, KeyCode::F(7));
    app.event(Event::Paste("keep".into()));
    let mut terminal = Terminal::new(TestBackend::new(108, 25)).unwrap();
    let mut cursor = |app: &mut App| {
        terminal
            .draw(|frame| app.draw_at(frame, Instant::now() + Duration::from_millis(300)))
            .unwrap();
        assert!(terminal.backend().cursor_visible());
        terminal.backend().cursor_position()
    };
    let initial = cursor(&mut app);
    assert_eq!(initial.x, app.screen.input.x + 4);
    assert_eq!(initial.y, app.screen.input.y);
    let area = app.screen.main;
    mouse(&mut app, DOWN, area.x, area.y);
    mouse(&mut app, DRAG, area.x + 2, area.y);
    mouse(&mut app, UP, area.x + 2, area.y);
    assert_eq!(cursor(&mut app), initial);
    let layer = app.sidebar.layers[0].area;
    mouse(&mut app, DOWN, layer.x + 2, layer.y + 1);
    assert_eq!(cursor(&mut app), initial);
    assert!(app.popup.as_ref().unwrap().area.bottom() <= app.screen.input_box.y);
    key(&mut app, KeyCode::Char('Ｘ'));
    assert!(app.popup.is_none());
    key(&mut app, KeyCode::Tab);
    assert_eq!(cursor(&mut app).x, initial.x + 2);
    key(&mut app, KeyCode::Char('A'));
    app.open(Dialog::Sessions(vec![]));
    let search = cursor(&mut app);
    assert!(app.popup.as_ref().unwrap().area.contains(search));
    key(&mut app, KeyCode::Char('ｓ'));
    assert_eq!(cursor(&mut app).x, search.x + 2);
    key(&mut app, KeyCode::Esc);
    assert_eq!(cursor(&mut app).x, initial.x + 3);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Send("keepＸA".into()))
    );
}

#[test]
fn sidebar_toggle_gives_space_to_the_transcript_and_keeps_input_on_narrow_terminals() {
    let mut app = App::default();
    present(&mut app, &running("task", 2), None);
    draw(&mut app, 104, 25);
    assert!(app.screen.sidebar.is_empty());
    assert_eq!(app.screen.main.y, 0);
    key(&mut app, KeyCode::F(7));
    let frame = draw(&mut app, 104, 25);
    let w = app.screen.main.width;
    let sidebar = app.screen.sidebar.width;
    assert!(sidebar > 0);
    assert!(line(&frame, 0).contains("▸ Tools (0)"));
    assert_eq!(app.sidebar.layers[0].area.y, 1);
    assert!(line(&frame, 1).contains("#1"));
    key(&mut app, KeyCode::F(7));
    draw(&mut app, 104, 25);
    assert!(app.screen.sidebar.is_empty());
    assert_eq!(app.screen.main.width, w + sidebar);
    command(&mut app, "/sidebar");
    draw(&mut app, 104, 25);
    assert_eq!(app.screen.sidebar.width, sidebar);
    draw(&mut app, 45, 18);
    assert_eq!(app.screen.sidebar.width, 45);
    assert!(!app.screen.input.is_empty());
    assert!(app.screen.sidebar.bottom() <= app.screen.input_box.y);
    command(&mut app, "/sidebar");
    draw(&mut app, 45, 18);
    assert!(app.screen.sidebar.is_empty());
}

fn tool_step(id: impl ToString) -> Step {
    Step::Spawn(
        Spawn::new(
            ToolId::new("local", "demo", "fs", "read"),
            id.to_string(),
            Value::Null,
            Default::default(),
        )
        .unwrap(),
    )
}

#[test]
fn sidebar_folds_tools_without_hiding_models_or_losing_the_selected_instance() {
    let mut app = App::default();
    let mut tree = running("task", 2);
    present(&mut app, &tree, None);
    key(&mut app, KeyCode::F(7));
    draw(&mut app, 100, 24);
    for _ in 0..2 {
        app.event(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)));
    }
    let model = Step::Spawn(
        Spawn::new(
            ToolId::model("demo", "review"),
            "delegate",
            json!([Content::new_text("Check")]),
            Default::default(),
        )
        .unwrap(),
    );
    tree.reduce(event::Event::Completed {
        node: 2,
        job: 2,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("Run")],
        )),
        plan: Some(Plan {
            steps: vec![tool_step("a"), model, tool_step("b")],
        }),
    });
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 100, 24);
    let area = app.sidebar.layers[0].area;
    assert!(line(&frame, 0).contains("▸ Tools (2)"));
    assert!(line(&frame, area.y + 2).contains("└─#5 ▶ review"));
    assert!(line(&frame, area.y + 3).contains("▎└─#3"));
    assert!(!area.rows().any(|r| line(&frame, r.y).contains("read")));

    mouse(&mut app, DOWN, area.x + 3, 0);
    assert!(app.popup.is_none());
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 100, 24);
    assert!(line(&frame, 0).contains("▾ Tools (2)"));
    assert!(line(&frame, area.y + 2).contains("├─#4 ▶ read"));
    assert!(line(&frame, area.y + 3).contains("├─#5 ▶ review"));
    assert!(line(&frame, area.y + 4).contains("└─#6 ▶ read"));
    assert!(line(&frame, area.y + 5).contains("▎└─#3"));
    mouse(&mut app, DOWN, area.x + 3, area.y + 4);
    assert!(matches!(app.popup.as_ref().unwrap().kind, Dialog::Node(6)));
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::F(9));
    let frame = draw(&mut app, 45, 18);
    assert!(line(&frame, 0).contains("▸ Tools (2)"));
    key(&mut app, KeyCode::Enter);
    assert!(matches!(app.popup.as_ref().unwrap().kind, Dialog::Node(2)));
}

#[test]
fn sidebar_switch_stays_pinned_while_scrolling_many_tools() {
    let mut app = App::default();
    let mut tree = running("task", 0);
    let steps = (0..64).map(tool_step).collect();
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("read")],
        )),
        plan: Some(Plan { steps }),
    });
    present(&mut app, &tree, None);
    key(&mut app, KeyCode::F(7));
    let frame = draw(&mut app, 45, 18);
    let area = app.sidebar.layers[0].area;
    assert!(line(&frame, 0).contains("▸ Tools (64)"));
    assert!(line(&frame, area.y + 1).trim().is_empty());
    mouse(&mut app, MouseEventKind::ScrollDown, area.x, area.y);
    key(&mut app, KeyCode::F(9));
    let frame = draw(&mut app, 45, 18);
    assert!(line(&frame, area.y).contains("▎#1"));
    mouse(&mut app, MouseEventKind::ScrollDown, area.x, area.y);
    let frame = draw(&mut app, 45, 18);
    assert!(line(&frame, 0).contains("▾ Tools (64)"));
    assert_eq!(app.sidebar.layers[0].list.scroll.top, 3);
    mouse(&mut app, DOWN, area.x + 2, 0);
    let frame = draw(&mut app, 45, 18);
    assert!(line(&frame, area.y).contains("▎#1"));
    assert_eq!(app.sidebar.layers[0].list.scroll.top, 0);
}

#[test]
fn escape_cancels_the_main_task_while_popup_escape_only_closes() {
    let mut app = App::default();
    present(&mut app, &running("task", 1), None);
    key(&mut app, KeyCode::F(1));
    assert_eq!(key(&mut app, KeyCode::Esc), Action::None);
    assert!(app.popup.is_none());
    assert_eq!(
        command(&mut app, "/cancel"),
        Action::Request(Request::CancelTask)
    );
    app.event(Event::Paste("Unsent draft".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(
        key(&mut app, KeyCode::Esc),
        Action::Request(Request::CancelTask)
    );
    assert_eq!(app.editor.value, "Unsent draft");
}

#[test]
fn two_interrupts_quit_even_in_a_popup_but_a_single_interrupt_keeps_the_task_running() {
    let mut app = App::default();
    present(&mut app, &running("task", 0), None);
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    let frame = draw(&mut app, 90, 24);
    assert!(!line(&frame, app.screen.input_box.bottom() - 1).contains("Ctrl+C"));
    key(&mut app, KeyCode::F(1));
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    let frame = draw(&mut app, 46, 12);
    assert!((0..12).all(|y| !line(&frame, y).contains("Press Ctrl+C again")));
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        let key = KeyEvent::new_with_kind(KeyCode::Char('c'), KeyModifiers::CONTROL, kind);
        assert_eq!(app.event(Event::Key(key)), Action::None);
    }
    assert_eq!(ctrl(&mut app, 'c'), Action::Quit);
}

#[test]
fn interrupt_times_out_and_the_next_press_starts_a_new_window() {
    let mut app = App::default();
    let now = Instant::now();
    assert_eq!(app.interrupt(now), Action::None);
    assert_eq!(app.interrupt(now + Duration::from_secs(2)), Action::None);
    assert_eq!(
        app.interrupt(now + Duration::from_millis(3999)),
        Action::Quit
    );
    assert!(app.interrupt.is_none());
}

#[test]
fn interrupt_clears_input_before_copying_the_transcript_or_confirming_exit() {
    let mut app = App::default();
    present(&mut app, &running("copy", 0), None);
    draw(&mut app, 100, 18);
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    app.event(Event::Paste("draft".into()));
    app.event(Event::Key(KeyEvent::new(
        KeyCode::Home,
        KeyModifiers::SHIFT,
    )));
    assert_eq!(app.editor.selected(), Some("draft"));
    app.main.pane.selection = Some(0..4);
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert!(app.editor.value.is_empty());
    assert!(app.editor.selected().is_none());
    assert!(app.interrupt.is_none());
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("copy".into()));
    mouse(&mut app, DOWN, 1, 1);
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert_eq!(ctrl(&mut app, 'c'), Action::Quit);
}

#[test]
fn interrupt_dismisses_the_command_before_clearing_the_underlying_draft() {
    let mut app = App::default();
    app.event(Event::Paste("draft\nline two".into()));
    app.editor.select(0, 0);
    app.event(Event::Paste("/efforts ".into()));
    assert!(app.draft.is_some());
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert_eq!(app.editor.value, "draft\nline two");
    assert!(app.draft.is_none() && app.interrupt.is_none());
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert!(app.editor.value.is_empty() && app.interrupt.is_none());
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert_eq!(ctrl(&mut app, 'c'), Action::Quit);
}

#[test]
fn interrupt_clears_only_the_active_session_search_and_resets_its_list() {
    let mut app = App::default();
    app.event(Event::Paste("draft".into()));
    app.open(Dialog::Sessions(vec![]));
    app.event(Event::Paste("filter".into()));
    app.popup.as_mut().unwrap().list.selected = 2;
    key(&mut app, KeyCode::Char('/'));
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert_eq!(app.popup.as_ref().unwrap().filter.value, "filter");
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    let popup = app.popup.as_ref().unwrap();
    assert!(popup.filter.value.is_empty());
    assert_eq!(popup.list.selected, 0);
    assert!(app.interrupt.is_none());
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert_eq!(app.editor.value, "draft");
    assert_eq!(ctrl(&mut app, 'c'), Action::Quit);
}

#[test]
fn interrupt_cannot_clear_or_copy_a_draft_behind_the_setup_form() {
    let mut app = App::default();
    app.event(Event::Paste("draft".into()));
    app.editor.select(0, 5);
    app.start_login();
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    assert_eq!(app.editor.selected(), Some("draft"));
    assert_eq!(ctrl(&mut app, 'c'), Action::Quit);
}

#[test]
fn escape_can_cancel_a_submission_before_the_first_snapshot() {
    let mut app = App::default();
    assert_eq!(
        command(&mut app, "start"),
        Action::Request(Request::Send("start".into()))
    );
    assert_eq!(
        key(&mut app, KeyCode::Esc),
        Action::Request(Request::CancelTask)
    );
}

#[test]
fn retired_commands_are_unavailable_on_the_main_screen_and_in_popups() {
    let mut app = App::default();
    let removed = [
        "/open",
        "/tools",
        "/copy",
        "/approvals",
        "/top",
        "/bottom",
        "/pageup",
        "/pagedown",
        "/next",
        "/previous",
        "/select",
        "/clear",
        "/newline",
    ];
    for popup in [None, Some(Dialog::Node(1)), Some(Dialog::Manage)] {
        if let Some(popup) = popup {
            app.open(popup);
        }
        key(&mut app, KeyCode::Char('/'));
        let commands = app.editor.commands();
        assert!(!commands.is_empty());
        assert!(
            commands
                .iter()
                .all(|cmd| !removed.contains(&cmd.name().as_ref()))
        );
        key(&mut app, KeyCode::Esc);
    }
}

#[test]
fn shift_tab_requests_a_persisted_level_without_editing_the_draft() {
    let mut app = App::default();
    app.event(Event::Paste("draft ＡＢ".into()));
    assert_eq!(app.catalog.reason().label(), "medium");
    for (level, color) in [
        ("high", GOLD),
        ("xhigh", ORANGE),
        ("max", CORAL),
        ("none", MUTED),
        ("low", SKY),
        ("medium", MINT),
    ] {
        assert_eq!(
            key(&mut app, KeyCode::BackTab),
            Action::Request(Request::NextReason)
        );
        let mut catalog = Catalog::default();
        catalog.snapshot.config = app.catalog.reason().next().config();
        app.update(Update::Resources(catalog, Refresh::Sync));
        let frame = draw(&mut app, 60, 18);
        let area = app.screen.input_box;
        let bottom = area.bottom() - 1;
        let models = app.screen.models;
        assert_eq!(models.y + 1, area.y);
        assert!(line(&frame, models.y).contains(level));
        assert!(!line(&frame, bottom).contains(level));
        assert_eq!(frame[(area.x, area.y)].fg, color);
        assert_eq!(frame[(models.right() + 1, models.y)].fg, color);
        assert_eq!(app.editor.value, "draft ＡＢ");
    }
    assert_eq!(
        app.event(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT))),
        Action::Request(Request::NextReason)
    );
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Send("draft ＡＢ".into()))
    );
}

#[test]
fn efforts_opens_on_the_saved_level_and_keeps_the_draft_until_confirmation() {
    let mut app = App::default();
    app.event(Event::Paste("saved draft".into()));
    ctrl(&mut app, 'a');
    assert_eq!(command(&mut app, "/efforts"), Action::None);
    assert_eq!(
        app.editor.chosen(),
        Some(Command::SetReason(Reason::default()))
    );
    let frame = draw(&mut app, 70, 22);
    let menu = app.screen.menu;
    assert!(line(&frame, menu.y).contains("Effort · medium"));
    for (i, reason) in REASONS.iter().enumerate() {
        let label = reason.label();
        let y = menu.y + 1 + i as u16;
        assert!(line(&frame, y).contains(&format!("/efforts {label}")));
        assert_eq!(frame[(menu.x + 3, y)].fg, reason.color());
    }
    key(&mut app, KeyCode::Down);
    let Action::Request(Request::SetReason(selected)) = key(&mut app, KeyCode::Enter) else {
        panic!("expected a reason selection");
    };
    assert_eq!(selected.label(), "high");
    assert_eq!(app.editor.value, "saved draft");
    assert_eq!(app.catalog.reason().label(), "medium");
    let mut catalog = Catalog::default();
    catalog.snapshot.config = selected.config();
    app.update(Update::Resources(catalog, Refresh::Sync));
    app.event(Event::Paste("/ef".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.value, "/efforts ");
    assert_eq!(app.editor.chosen(), Some(Command::SetReason(selected)));
    key(&mut app, KeyCode::Down);
    assert_eq!(key(&mut app, KeyCode::Esc), Action::None);
    assert_eq!(app.editor.value, "saved draft");
    assert_eq!(app.catalog.reason(), selected);
}

#[test]
fn efforts_supports_direct_values_completion_and_mouse_selection_on_short_screens() {
    let mut app = App::default();
    for reason in REASONS {
        let label = reason.label();
        assert!(matches!(
            command(&mut app, &format!("/efforts {label}")),
            Action::Request(Request::SetReason(level)) if level.label() == label
        ));
    }
    app.event(Event::Paste("/EFFORTS   XH".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.value, "/efforts xhigh");
    assert!(matches!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::SetReason(level)) if level.label() == "xhigh"
    ));
    assert_eq!(command(&mut app, "/efforts invalid"), Action::None);
    assert_eq!(app.notice.as_ref().unwrap().text, "Invalid effort");
    assert_eq!(app.editor.value, "/efforts invalid");
    assert_eq!(key(&mut app, KeyCode::Esc), Action::None);
    command(&mut app, "/efforts");
    let frame = draw(&mut app, 20, 10);
    let menu = app.screen.menu;
    assert!(line(&frame, menu.y).contains("Effort · medium"));
    let row = menu.bottom() - 2;
    assert!(line(&frame, row).contains("/efforts high"));
    assert!(matches!(
        mouse(&mut app, DOWN, menu.x + 3, row),
        Action::Request(Request::SetReason(level)) if level.label() == "high"
    ));
    assert_eq!(
        command(&mut app, "//efforts max"),
        Action::Request(Request::Send("/efforts max".into()))
    );
}

#[test]
fn reason_border_dims_during_session_search_and_keeps_error_feedback_distinct() {
    let mut app = App::default();
    app.catalog
        .snapshot
        .config
        .insert("reason".into(), "xhigh".into());
    app.open(Dialog::Sessions(vec![]));
    let frame = draw(&mut app, 72, 22);
    let area = app.screen.input_box;
    assert_eq!(frame[(area.x, area.y)].fg, LINE);
    key(&mut app, KeyCode::Esc);
    app.error("Save failed".into());
    let frame = draw(&mut app, 72, 22);
    assert_eq!(frame[(area.x, area.y)].fg, ORANGE);
    assert_eq!(frame[(area.x + 2, area.bottom() - 1)].fg, RED);
    assert!(line(&frame, app.screen.models.y).contains("xhigh"));
}

#[test]
fn shell_movement_preserves_graphemes_and_shift_enter_inserts_a_new_line() {
    let mut app = App::default();
    app.event(Event::Paste("ＯＫ".into()));
    let modified = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    app.event(modified(KeyCode::Enter, KeyModifiers::SHIFT));
    app.event(Event::Paste("Ａ👩‍💻Ｂ".into()));
    ctrl(&mut app, 'a');
    assert!(app.editor.selection().is_none());
    ctrl(&mut app, 'f');
    key(&mut app, KeyCode::Char('Ｘ'));
    ctrl(&mut app, 'e');
    ctrl(&mut app, 'b');
    key(&mut app, KeyCode::Char('Ｙ'));
    draw(&mut app, 100, 25);
    assert!(app.screen.sidebar.is_empty());
    ctrl(&mut app, 'j');
    app.event(modified(KeyCode::Enter, KeyModifiers::ALT));
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Send("ＯＫ\nＡＸ👩‍💻Ｙ\n\nＢ".into()))
    );
}

#[test]
fn commands_at_the_start_of_a_draft_preserve_it_and_middle_slashes_are_plain_text() {
    let mut app = App::default();
    present(&mut app, &running("task", 1), None);
    app.event(Event::Paste("saved draft".into()));
    draw(&mut app, 48, 20);
    ctrl(&mut app, 'a');
    command(&mut app, "/sidebar");
    draw(&mut app, 48, 20);
    assert!(!app.screen.sidebar.is_empty());
    assert_eq!(app.editor.value, "saved draft");
    ctrl(&mut app, 'e');
    key(&mut app, KeyCode::Char('/'));
    key(&mut app, KeyCode::Char('a'));
    assert_eq!(app.editor.value, "saved draft/a");
}

#[test]
fn releasing_a_mouse_selection_copies_it_without_feedback() {
    let mut app = App::default();
    present(&mut app, &running("demo", 0), None);
    draw(&mut app, 110, 24);
    let area = app.screen.main;
    mouse(&mut app, DOWN, area.x, area.y + 1);
    assert_eq!(mouse(&mut app, DRAG, area.x + 4, area.y + 1), Action::None);
    assert_eq!(
        mouse(&mut app, UP, area.x + 4, area.y + 1),
        Action::Copy("demo".into())
    );
    assert!(app.notice.is_none());
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("demo".into()));
    mouse(&mut app, DOWN, area.x, area.y + 2);
    assert_eq!(mouse(&mut app, UP, area.x, area.y + 2), Action::None);
}

#[test]
fn popup_commands_target_the_visible_instance_and_keep_the_draft() {
    let mut app = App::default();
    present(&mut app, &running("task", 1), None);
    app.event(Event::Paste("draft".into()));
    app.open(Dialog::Node(2));
    key(&mut app, KeyCode::Char('/'));
    let frame = draw(&mut app, 100, 25);
    let rows: String = (0..25).map(|i| line(&frame, i)).collect();
    assert!(rows.contains("/context") && rows.contains("/cancel") && rows.contains("/close"));
    let menu = app.screen.menu;
    assert!(line(&frame, menu.y + 1).contains("Esc"));
    let cancel = line(&frame, menu.y + 3);
    assert!(cancel.contains("/cancel") && cancel.contains("Ctrl+X") && !cancel.contains("Esc"));
    assert!(!rows.contains("/approve"));
    assert_eq!(
        command(&mut app, "cancel"),
        Action::Request(Request::Cancel(2))
    );
    command(&mut app, "/context");
    assert!(app.details);
    assert!(app.popup.is_some());
    assert_eq!(app.editor.value, "draft");
    command(&mut app, "/close");
    assert!(app.popup.is_none());
    command(&mut app, "more");
    assert!(app.editor.value.is_empty());
}

#[test]
fn typing_in_a_read_only_popup_resumes_the_draft_and_session_search_stays_local() {
    let mut app = App::default();
    app.event(Event::Paste("tex".into()));
    key(&mut app, KeyCode::F(1));
    key(&mut app, KeyCode::Char('t'));
    assert!(app.popup.is_none());
    assert_eq!(app.editor.value, "text");
    app.open(Dialog::Sessions(vec![]));
    key(&mut app, KeyCode::Char('s'));
    app.event(Event::Paste("earch".into()));
    assert_eq!(app.popup.as_ref().unwrap().filter.value, "search");
    let frame = draw(&mut app, 20, 10);
    let search_row = app.popup.as_ref().unwrap().body.y - 1;
    assert!(line(&frame, search_row).contains("Find search"));
    assert_eq!(app.editor.value, "text");
}

#[test]
fn session_search_accepts_slashes_and_can_close_without_a_function_key() {
    let mut app = App::default();
    app.event(Event::Paste("draft".into()));
    app.open(Dialog::Sessions(vec![]));
    for c in "folder//path".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.popup.as_ref().unwrap().filter.value, "folder/path");
    command(&mut app, "/close");
    assert!(app.popup.is_none());
    assert_eq!(app.editor.value, "draft");
}

#[test]
fn a_literal_slash_from_a_popup_is_inserted_into_the_original_draft() {
    let mut app = App::default();
    app.event(Event::Paste("dir".into()));
    app.open(Dialog::Help);
    assert_eq!(
        command(&mut app, "//file"),
        Action::Request(Request::Send("dir/file".into()))
    );
    app.open(Dialog::Help);
    assert_eq!(
        command(&mut app, "//help"),
        Action::Request(Request::Send("/help".into()))
    );
}

#[test]
fn tree_selection_keeps_the_draft_active_and_survives_resize() {
    let mut app = App::default();
    present(&mut app, &running("task", 1), None);
    draw(&mut app, 44, 18);
    key(&mut app, KeyCode::F(7));
    let frame = draw(&mut app, 44, 18);
    let tree = app.sidebar.layers[0].area;
    assert_eq!(app.screen.sidebar.width, 44);
    let root = line(&frame, tree.y);
    let child = line(&frame, tree.y + 1);
    assert!(
        root.contains("◷ Root") && !root.contains("Waiting"),
        "{root}"
    );
    assert!(
        child.contains("▶ child0") && !child.contains("Running"),
        "{child}"
    );
    app.event(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)));
    draw(&mut app, 96, 25);
    assert!(!app.screen.sidebar.is_empty());
    assert_eq!(app.sidebar.layers[0].list.selected, 1);
    key(&mut app, KeyCode::Enter);
    assert!(matches!(
        app.popup.as_ref().map(|p| &p.kind),
        Some(Dialog::Node(2))
    ));
}

#[test]
fn cancelling_preserves_a_draft_with_an_escaped_leading_slash() {
    let mut app = App::default();
    present(&mut app, &running("task", 0), None);
    app.event(Event::Paste("//tmp/example".into()));
    assert_eq!(
        key(&mut app, KeyCode::Esc),
        Action::Request(Request::CancelTask)
    );
    assert_eq!(app.editor.value, "//tmp/example");
}

#[test]
fn log_level_menu_handles_prefixes_invalid_values_and_small_terminals() {
    let mut app = App::default();
    app.logs.level = LevelFilter::WARN;
    app.event(Event::Paste("/loglevel".into()));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(
        app.editor.chosen(),
        Some(Command::SetLevel(LevelFilter::WARN))
    );
    let frame = draw(&mut app, 90, 25);
    assert!(line(&frame, app.screen.menu.y).contains("Logs · warn"));
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    let frame = draw(&mut app, 42, 10);
    let menu = app.screen.menu;
    assert!(line(&frame, menu.bottom() - 2).contains("/loglevel off"));
    assert_eq!(
        mouse(&mut app, DOWN, menu.x + 3, menu.bottom() - 2),
        Action::LogLevel(LevelFilter::OFF)
    );
    app.event(Event::Paste("/LOGLEVEL   D".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.value, "/loglevel debug");
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::LogLevel(LevelFilter::DEBUG)
    );
    for (arg, level) in [
        ("error", LevelFilter::ERROR),
        ("tr", LevelFilter::TRACE),
        ("i", LevelFilter::INFO),
    ] {
        app.event(Event::Paste(format!("/loglevel {arg}")));
        assert_eq!(key(&mut app, KeyCode::Enter), Action::LogLevel(level));
    }
    app.event(Event::Paste("/loglevel verbose".into()));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.editor.value, "/loglevel verbose");
    assert_eq!(app.notice.as_ref().unwrap().text, "Invalid log level");
    key(&mut app, KeyCode::Esc);
    app.event(Event::Paste("//loglevel debug".into()));
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Send("/loglevel debug".into()))
    );
}

#[test]
fn log_popup_follows_events_and_freezes_selection_until_end() {
    let mut app = App::default();
    let append = |app: &mut App| {
        app.logs.total += 1;
        app.logs.entries.push_back(Arc::new(Entry {
            time: NaiveTime::MIN,
            level: Level::WARN,
            target: "module::store".into(),
            message: format!("Logs #{:02} · cannot load\nmodule=demo", app.logs.total),
        }));
    };
    for _ in 0..20 {
        append(&mut app);
    }
    let frame = draw(&mut app, 96, 20);
    assert!((0..frame.area.height).all(|y| !line(&frame, y).contains("Logs")));
    mouse(&mut app, DOWN, 3, frame.area.bottom() - 1);
    assert!(app.popup.is_none());
    key(&mut app, KeyCode::F(4));
    draw(&mut app, 96, 20);
    let popup = app.popup.as_ref().unwrap();
    assert!(matches!(popup.kind, Dialog::Logs(_)));
    assert!(popup.transcript.pane.scroll.top > 0);
    assert!(popup.transcript.pane.doc.text().contains("module::store"));
    assert!(popup.transcript.pane.doc.text().contains("module=demo"));
    let area = popup.body;
    key(&mut app, KeyCode::Home);
    draw(&mut app, 96, 20);
    mouse(&mut app, DOWN, area.x, area.y + 1);
    mouse(&mut app, DRAG, area.x + 7, area.y + 1);
    mouse(&mut app, UP, area.x + 7, area.y + 1);
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("Logs #01".into()));
    app.logs.entries.pop_front();
    append(&mut app);
    let frame = draw(&mut app, 52, 16);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.y).contains("Paused +1"));
    assert!(!popup.transcript.pane.doc.text().contains("#21"));
    assert_eq!(app.copy(), Action::Copy("Logs #01".into()));
    key(&mut app, KeyCode::End);
    draw(&mut app, 52, 16);
    let pane = &app.popup.as_ref().unwrap().transcript.pane;
    assert!(pane.scroll.follow && pane.selection.is_none());
    assert!(!pane.doc.text().contains("#01"));
    assert_eq!(pane.doc.text().matches("module::store").count(), 20);
    assert!(pane.doc.text().ends_with("#21 · cannot load\nmodule=demo"));
    append(&mut app);
    draw(&mut app, 52, 16);
    assert!(
        app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .ends_with("#22 · cannot load\nmodule=demo")
    );
    key(&mut app, KeyCode::F(4));
    assert!(app.popup.is_none());
    app.update(Update::Current(Current {
        id: "other".into(),
        ..Default::default()
    }));
    app.event(Event::Paste("/logs".into()));
    key(&mut app, KeyCode::Enter);
    draw(&mut app, 96, 20);
    assert!(
        app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .contains("#22")
    );
}

#[test]
fn node_popup_tracks_live_context_while_the_root_stays_pinned() {
    let mut app = App::default();
    let mut tree = running("root task", 1);
    key(&mut app, KeyCode::F(7));
    present(&mut app, &tree, Some((2, "## partial")));
    draw(&mut app, 100, 25);
    let layer = app.sidebar.layers[0].area;
    let main = app.main.pane.doc.text().to_owned();
    assert!(main.contains("root task") && !main.contains("partial"));
    mouse(&mut app, DOWN, layer.x + 3, layer.y + 1);
    draw(&mut app, 100, 25);
    let popup = app.popup.as_ref().unwrap();
    assert!(matches!(popup.kind, Dialog::Node(2)));
    assert!(popup.transcript.pane.doc.text().contains("child task"));
    assert!(
        popup.transcript.pane.doc.text().contains("◆ partial")
            || popup.transcript.pane.doc.text().contains("▸ partial")
    );
    present(&mut app, &tree, Some((2, "## partial two")));
    draw(&mut app, 100, 25);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert_eq!(text.matches("partial").count(), 1);
    assert!(text.contains("partial two"));
    assert_eq!(main, app.main.pane.doc.text());
    tree.reduce(event::Event::Completed {
        job: tree.node(2).unwrap().job().unwrap(),
        node: 2,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("## Final answer")],
        )),
        plan: None,
    });
    present(&mut app, &tree, None);
    draw(&mut app, 100, 25);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(text.contains("Final answer") && !text.contains("partial"));
    key(&mut app, KeyCode::Esc);
    assert!(app.popup.is_none());
}

#[test]
fn composer_uses_just_the_text_rows_and_its_border_at_every_height() {
    let mut app = App::default();
    draw(&mut app, 70, 24);
    assert_eq!(app.screen.input_box.height, 3);
    app.event(Event::Paste("first\nsecond".into()));
    for height in [24, 12, 18] {
        let frame = draw(&mut app, 70, height);
        let input = app.screen.input;
        let outer = app.screen.input_box;
        assert_eq!(input.height, 2);
        assert_eq!(input.y, outer.y + 1);
        assert_eq!(input.bottom() + 1, outer.bottom());
        assert!(line(&frame, input.y).contains("first"));
        assert!(line(&frame, input.y + 1).contains("second"));
    }
}

#[test]
fn user_text_has_a_full_width_background_without_role_labels() {
    let mut app = App::default();
    let input = format!("{}\n\nLast line", "ＡＢＣＤ".repeat(10));
    let tree = running(&input, 0);
    present(&mut app, &tree, Some((1, "reply")));
    let frame = draw(&mut app, 46, 20);
    let area = app.screen.main;
    let doc = &app.main.pane.doc;
    assert!(doc.text().starts_with(&input));
    assert!(!doc.text().contains("Windai"));
    assert!(!doc.text().contains("● You"));
    let last = doc.position(doc.text().find("Last line").unwrap()).0 as u16;
    let answer = doc.position(doc.text().find("reply").unwrap()).0 as u16;
    assert!(last >= 3);
    let bg = USER_BG;
    assert_eq!(frame[(area.x + 1, area.y + 1)].symbol(), "Ａ");
    assert_eq!(frame[(area.x + 1, area.y + 1)].fg, TEXT);
    assert_eq!(doc.position(0), (1, 1));
    assert_eq!(answer, last + 2);
    for x in area.x..area.right() - 1 {
        assert_edge(&frame, x, area.y, "▄", bg);
        assert_edge(&frame, x, area.y + last + 1, "▀", bg);
    }
    for y in area.y + 1..=area.y + last {
        assert_eq!(frame[(area.x - 1, y)].symbol(), "▎");
        for x in [area.x, area.right() - 2] {
            assert_eq!(frame[(x, y)].bg, bg);
            assert_eq!(frame[(x, y)].symbol(), " ");
        }
    }
    assert_eq!(frame[(area.x, area.y + answer)].bg, BG);
    assert_eq!(frame[(area.x - 1, area.y + answer)].symbol(), " ");
    let frame = draw(&mut app, 46, 20);
    assert_eq!(frame[(area.x, area.y + last)].bg, bg);
}

#[test]
fn abort_displays_one_status_instead_of_repeating_the_agent_marker() {
    let mut app = App::default();
    let mut tree = running("task", 0);
    tree.reduce(event::Event::Abort { node: 1 });
    present(&mut app, &tree, None);
    draw(&mut app, 80, 18);
    let text = app.main.pane.doc.text();
    assert!(text.contains("Stopped") && !text.contains("aborted"));
}

fn toggle_result(app: &mut App, number: usize) {
    let doc = &app.main.pane.doc;
    let row = doc
        .text()
        .match_indices(['▸', '▾'])
        .map(|(at, _)| doc.position(at).0)
        .filter(|&row| doc.background_at(row) == Some(SECONDARY_BG))
        .nth(number - 1)
        .unwrap();
    assert!(app.main.toggle_tool_at(row));
}

fn tool_results() -> Tree {
    let mut tree = running("List files", 0);
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![
                Content::new_text("## Looking up"),
                Content::new_tool_req("a", "app_m_builtin_m_fs_m_list_files", Some("{}")),
                Content::new_tool_req("b", "read_file", Some("{}")),
            ],
        )),
        plan: Some(Plan {
            steps: vec![
                Step::Deny {
                    call_id: "a".into(),
                    reason: "File list\n".repeat(500),
                },
                Step::Deny {
                    call_id: "b".into(),
                    reason: "File contents".into(),
                },
            ],
        }),
    });
    tree
}

#[test]
fn tool_headers_toggle_independently_without_reformatting_markdown() {
    let mut app = App::default();
    let tree = tool_results();
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 110, 30);
    let area = app.screen.main;
    let text = app.main.pane.doc.text();
    assert_eq!(text.matches("File list").count(), 1);
    assert!(
        text.contains("▸ list_files  Denied\n  File list…\n▸ read_file  Denied\n  File contents"),
        "{text}"
    );
    assert!(!text.contains("{}") && !text.contains("#1"));
    assert!(!text.contains("result"));
    assert!(!text.contains("_m_"));
    assert!(app.main.pane.doc.len() < 20);
    let y = (area.y..area.bottom())
        .find(|&y| {
            let row = line(&frame, y);
            row.contains('▸') && row.contains("list_files")
        })
        .unwrap();
    for x in [area.x, area.right() - 2] {
        assert_eq!(frame[(x, y)].bg, SECONDARY_BG);
        assert_eq!(frame[(x, y + 1)].bg, SECONDARY_BG);
        assert_edge(&frame, x, y - 1, "▄", SECONDARY_BG);
        assert_edge(&frame, x, y + 2, "▀", SECONDARY_BG);
        assert_edge(&frame, x, y + 3, "▄", SECONDARY_BG);
    }
    assert_eq!(frame[(area.x + 1, y)].symbol(), "▸");
    assert!(line(&frame, y - 2).contains("Looking up"));
    assert!(line(&frame, y + 4).contains("▸ read_file"));
    let name = &frame[(area.x + 3, y)];
    let summary = &frame[(area.x + 3, y + 1)];
    assert_eq!(name.fg, SECONDARY_TITLE);
    assert!(name.modifier.contains(Modifier::BOLD));
    assert_eq!(summary.fg, SECONDARY_TEXT);
    assert!(!summary.modifier.contains(Modifier::BOLD));
    assert_eq!(frame[(area.x + 15, y)].fg, SECONDARY_TEXT);
    MARKDOWN_PARSES.set(0);
    ROW_RENDERS.set(0);
    mouse(&mut app, DOWN, area.x + 2, y + 1);
    mouse(&mut app, UP, area.x + 2, y + 1);
    let frame = draw(&mut app, 110, 30);
    assert!(line(&frame, y).contains("▾ list_files"));
    assert!(line(&frame, y + 1).contains("Args  {}"));
    assert!(line(&frame, y + 2).contains("Out   File list"));
    assert!(!app.main.pane.doc.text().contains("_m_"));
    for row in y + 1..=y + 3 {
        assert_eq!(frame[(area.right() - 2, row)].bg, SECONDARY_BG);
        let value = &frame[(area.x + 9, row)];
        assert_eq!(value.fg, SECONDARY_TEXT);
        assert!(!value.modifier.contains(Modifier::BOLD));
    }
    assert_eq!(ROW_RENDERS.get(), usize::from(area.bottom() - y + 1));
    assert!(app.main.pane.doc.text().contains("File list"));
    assert!(!app.main.pane.doc.text().contains("▾ read_file"));
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    present(&mut app, &tree, Some((1, "Summarizing")));
    draw(&mut app, 110, 30);
    assert!(app.main.pane.doc.text().contains("File list"));
    mouse(&mut app, DOWN, area.x + 2, y);
    mouse(&mut app, UP, area.x + 2, y);
    draw(&mut app, 110, 30);
    assert_eq!(app.main.pane.doc.text().matches("File list").count(), 1);
    assert!(app.main.pane.doc.text().contains("Summarizing"));
    assert!(app.main.pane.scroll.follow);
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    app.open(Dialog::Node(1));
    draw(&mut app, 110, 30);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(text.contains("File list") && text.contains("File contents"));
    assert!(text.contains("▸ list_files") && !text.contains("{}"));
    let doc = &app.popup.as_ref().unwrap().transcript.pane.doc;
    for label in ["File list", "File contents"] {
        let row = doc.position(text.find(label).unwrap()).0;
        assert_eq!(doc.background_at(row), Some(SECONDARY_BG));
    }
}

#[test]
fn repeated_tool_calls_toggle_independently_by_output_on_narrow_screens() {
    let mut app = App::default();
    let mut tree = running("List", 0);
    let name = "long_tool_name".repeat(10);
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![
                Content::new_tool_req("one", &name, None::<String>),
                Content::new_tool_req("two", &name, None::<String>),
            ],
        )),
        plan: Some(Plan {
            steps: vec![
                Step::Deny {
                    call_id: "one".into(),
                    reason: "first result".into(),
                },
                Step::Deny {
                    call_id: "two".into(),
                    reason: "second result".into(),
                },
            ],
        }),
    });
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 22, 14);
    let rows: Vec<_> = (0..14)
        .map(|i| line(&frame, i))
        .filter(|s| s.contains('▸'))
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row.contains("long") && !row.contains('#'))
    );
    let area = app.screen.main;
    let second = (area.y..area.bottom())
        .find(|&y| line(&frame, y).contains("second result"))
        .unwrap();
    mouse(&mut app, DOWN, area.x + 4, second);
    mouse(&mut app, UP, area.x + 4, second);
    draw(&mut app, 22, 14);
    let text = app.main.pane.doc.text();
    assert!(
        text.contains("▸ long") && text.contains("first result\n▾ long"),
        "{text}"
    );
    assert_eq!(text.matches(&name).count(), 1);
}

#[test]
fn expanded_result_survives_reflow() {
    let mut app = App::default();
    let tree = tool_results();
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    toggle_result(&mut app, 2);
    key(&mut app, KeyCode::F(3));
    draw(&mut app, 44, 18);
    let text = app.main.pane.doc.text();
    assert!(
        text.contains("▾ read_file")
            && text.contains("▸ list_files")
            && text.contains("File contents")
    );
    let doc = &app.main.pane.doc;
    let row = doc.position(text.find("File contents").unwrap()).0;
    assert_eq!(doc.background_at(row), Some(SECONDARY_BG));
    assert_eq!(doc.background_at(row + 1), None);
    let frame = draw(&mut app, 22, 24);
    let row = (0..24)
        .find(|&y| line(&frame, y).contains("▾ read_file"))
        .unwrap();
    assert!(line(&frame, row + 1).contains("Args"));
    assert!(line(&frame, row + 2).contains("{}"));
    assert!(line(&frame, row + 3).contains("Out"));
    assert!(line(&frame, row + 4).contains("File contents"));
}

#[test]
fn streamed_tool_blocks_keep_their_background_without_coloring_adjacent_text() {
    let mut app = App::default();
    let mut tree = running("read", 0);
    let parts = vec![
        Content::new_text("Before"),
        Content::Reasoning {
            content: "Inspect the file".into(),
            signature: None,
        },
        Content::new_text("Between"),
        Content::new_tool_req(
            "one",
            "read",
            Some(r#"{"path":"a/long/file/name","token":"secret"}"#),
        ),
        Content::new_text("Following text"),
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
    for completed in [false, true] {
        if completed {
            tree.reduce(event::Event::Completed {
                node: 1,
                job: 1,
                result: Kind::message(Message::new(Role::Assistant, parts.clone())),
                plan: Some(Plan {
                    steps: vec![Step::Deny {
                        call_id: "one".into(),
                        reason: "denied".into(),
                    }],
                }),
            });
            present(&mut app, &tree, None);
        }
        let frame = draw(&mut app, 28, 25);
        let x = app.screen.main.x;
        let first = (0..25)
            .find(|&y| line(&frame, y).contains("Before"))
            .unwrap();
        assert_edge(&frame, x, first + 1, "▄", SECONDARY_BG);
        assert!(line(&frame, first + 2).contains("▸ thinking"));
        assert_edge(&frame, x, first + 3, "▀", SECONDARY_BG);
        assert!(line(&frame, first + 4).contains("Between"));
        assert_edge(&frame, x, first + 5, "▄", SECONDARY_BG);
        let last = (0..25)
            .find(|&y| line(&frame, y).contains("Following text"))
            .unwrap();
        assert_edge(&frame, x, last - 1, "▀", SECONDARY_BG);
        let doc = &app.main.pane.doc;
        assert!(!doc.text().contains(['▀', '▄']));
        if !completed {
            assert!(!doc.text().contains("secret"));
            let from = doc.position(doc.text().find("▸ read").unwrap()).0;
            let to = doc.position(doc.text().find("Following text").unwrap()).0;
            assert_eq!(to, from + 3);
            assert_eq!(doc.background_at(from), Some(SECONDARY_BG));
            assert_eq!(doc.background_at(from + 1), Some(SECONDARY_BG));
            assert!(app.main.toggle_tool_at(from));
            draw(&mut app, 28, 25);
        }
        let doc = &app.main.pane.doc;
        assert!(
            doc.text().contains("secret") && doc.text().contains("▾ read"),
            "{}",
            doc.text()
        );
        let to = doc.position(doc.text().find("Following text").unwrap()).0;
        assert_eq!(doc.background_at(to), None);
    }
}

#[test]
fn tool_replacement_keeps_following_results_and_live_content_aligned() {
    let mut app = App::default();
    let tree = tool_results();
    present(&mut app, &tree, Some((1, "## Live")));
    draw(&mut app, 100, 24);
    for (which, first, second) in [
        (1, true, false),
        (0, true, true),
        (1, false, true),
        (0, false, false),
    ] {
        toggle_result(&mut app, 2 - which);
        let tail = format!("## Live {which} {first} {second}");
        present(&mut app, &tree, Some((1, &tail)));
        key(&mut app, KeyCode::End);
        draw(&mut app, 100, 24);
        let doc = &app.main.pane.doc;
        assert_eq!(doc.text().contains("▾ list_files"), first);
        assert_eq!(doc.text().contains("▾ read_file"), second);
        assert_eq!(doc.text().matches("Live").count(), 1);
        assert!(doc.text().ends_with(&tail[3..]));
        let at = doc.text().find("Live").unwrap();
        let (row, col) = doc.position(at);
        assert_eq!(doc.hit(row, col).start, at);
    }
    toggle_result(&mut app, 2);
    app.update(Update::Current(Current {
        id: "different".into(),
        ..Current::default()
    }));
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    assert!(!app.main.pane.doc.text().contains("▾ read_file"));
}

#[test]
fn wheel_only_paints_newly_exposed_rows() {
    let mut app = App::default();
    let tree = running("task", 0);
    let markdown = (0..80)
        .map(|i| format!("**Number** {i}\n\n"))
        .collect::<String>();
    present(&mut app, &tree, Some((1, &markdown)));
    let first = draw(&mut app, 100, 24);
    let area = app.screen.main;
    let top = app.main.pane.scroll.top;
    ROW_RENDERS.set(0);
    MARKDOWN_PARSES.set(0);
    mouse(&mut app, MouseEventKind::ScrollUp, area.x, area.y);
    let second = draw(&mut app, 100, 24);
    assert_eq!(app.main.pane.scroll.top, top - 3);
    for y in area.top()..area.bottom() - 3 {
        for x in area.left()..area.right() - 1 {
            assert_eq!(first[(x, y)], second[(x, y + 3)]);
        }
    }
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    assert_eq!(ROW_RENDERS.get(), 3);
}

#[test]
fn activity_stays_above_usage_and_redraws_only_while_visible_and_busy() {
    let mut app = App::default();
    let mut tree = running("task", 1);
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 100, 24);
    let row = app.screen.activity;
    assert_eq!(row.y, app.screen.main.bottom());
    assert_eq!(row.x, app.screen.models.x);
    assert_eq!(row.bottom(), app.screen.models.y);
    assert!(line(&frame, row.y).contains("✦ Waiting ("));
    assert!(!app.main.pane.doc.text().contains("Waiting for children"));
    assert!(app.tick());

    tree.reduce(event::Event::Completed {
        node: 2,
        job: 2,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("Done")],
        )),
        plan: None,
    });
    present(&mut app, &tree, Some((1, "More output")));
    let frame = draw(&mut app, 100, 24);
    assert!(line(&frame, row.y).contains("✦ Running ("));
    assert!(app.main.pane.doc.text().contains("More output"));
    MARKDOWN_PARSES.set(0);
    ROW_RENDERS.set(0);
    assert!(app.tick());
    draw(&mut app, 100, 24);
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    assert_eq!(ROW_RENDERS.get(), 0);

    key(&mut app, KeyCode::F(8));
    draw(&mut app, 45, 16);
    assert!(app.screen.activity.is_empty());
    assert!(!app.tick());
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::F(7));
    draw(&mut app, 45, 16);
    assert_eq!(app.screen.sidebar.bottom(), app.screen.activity.y);
    assert!(app.tick());
    key(&mut app, KeyCode::Char('/'));
    draw(&mut app, 45, 16);
    assert!(!app.screen.menu.is_empty());
    assert!(!app.tick());
    key(&mut app, KeyCode::Esc);

    tree.reduce(event::Event::Abort { node: 1 });
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    assert!(app.screen.activity.is_empty());
    assert_eq!(app.screen.main.bottom(), app.screen.models.y);
    assert!(!app.tick());
}

#[test]
fn stream_update_only_formats_the_changed_block() {
    let mut app = App::default();
    let tree = running("task", 0);
    present(&mut app, &tree, None);
    let frame = draw(&mut app, 100, 24);
    assert!(line(&frame, app.screen.activity.y).contains("✦ Running ("));
    assert!(!app.main.pane.doc.text().contains("Requesting"));
    present(&mut app, &tree, Some((1, "## Heading")));
    let mut view = app.current.view.clone();
    for text in ["Draft", "Final"] {
        view.live
            .get_mut(&1)
            .unwrap()
            .blocks
            .insert(1, Arc::new(Block::new(1, Content::new_text(text))));
        app.update(Update::Current(Current {
            id: "demo".into(),
            view: view.clone(),
            ..Current::default()
        }));
        MARKDOWN_PARSES.set(0);
        draw(&mut app, 100, 24);
    }
    let text = app.main.pane.doc.text();
    assert!(!text.contains("Requesting"));
    assert!(text.contains("Heading") && text.contains("Final") && !text.contains("Draft"));
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    MARKDOWN_PARSES.set(0);
    ROW_RENDERS.set(0);
    let blocks = &mut view.live.get_mut(&1).unwrap().blocks;
    Arc::make_mut(blocks.get_mut(&0).unwrap()).append_text(" 2");
    app.update(Update::Current(Current {
        id: "demo".into(),
        view,
        ..Current::default()
    }));
    draw(&mut app, 100, 24);
    let text = app.main.pane.doc.text();
    assert!(text.contains("Heading 2") && text.ends_with("Final"));
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    assert_eq!(ROW_RENDERS.get(), 1);
}

#[test]
fn live_markdown_reuses_unchanged_lines_and_detects_style_changes() {
    let mut app = App::default();
    let tree = running("task", 0);
    let prefix = "ＯＫ **wrap** example ".repeat(30);
    present(&mut app, &tree, Some((1, &format!("{prefix}\n\nWrit"))));
    draw(&mut app, 100, 24);
    ROW_RENDERS.set(0);
    present(&mut app, &tree, Some((1, &format!("{prefix}\n\nWriting"))));
    draw(&mut app, 100, 24);
    assert!(app.main.pane.doc.text().ends_with("Writing"));
    assert_eq!(ROW_RENDERS.get(), 1);
    present(
        &mut app,
        &tree,
        Some((1, &format!("{prefix}\n\n**Writing**"))),
    );
    let frame = draw(&mut app, 100, 24);
    let pane = &app.main.pane;
    let (row, _) = pane.doc.position(pane.doc.text().find("Writing").unwrap());
    let y = app.screen.main.y + (row - pane.scroll.top) as u16;
    assert!(
        frame[(app.screen.main.x, y)]
            .modifier
            .contains(Modifier::BOLD)
    );
}

#[test]
fn finishing_a_stream_and_toggling_context_details_reuse_assistant_markdown() {
    let mut app = App::default();
    let mut tree = Tree::new(broadcast::channel(64).0, Arc::new(Router::new()));
    tree.reduce(event::Event::AppendPrompt {
        node: None,
        prompt: Message::new(Role::System, vec![Content::new_text("System prompt")]),
    });
    tree.reduce(event::Event::AppendPrompt {
        node: None,
        prompt: Message::new(
            Role::User,
            vec![
                Content::new_text("Extra prompt"),
                Content::new_text("More context"),
            ],
        ),
    });
    tree.reduce(event::Event::Enqueue {
        config: None,
        node: None,
        input: Message::new(Role::User, vec![Content::new_text("task")]),
    });
    present(&mut app, &tree, Some((1, "## Body")));
    draw(&mut app, 100, 24);
    MARKDOWN_PARSES.set(0);
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("## Body")],
        )),
        plan: None,
    });
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    assert!(!app.main.pane.doc.text().contains("Generating"));
    assert!(!app.main.pane.doc.text().contains("System prompt"));
    let transcript = app.main.pane.doc.text();
    assert!(transcript.contains("Additional context"));
    assert!(!transcript.contains("Extra prompt") && !transcript.contains("More context"));
    assert_eq!(transcript.matches("task").count(), 1);
    assert!(!app.main.pane.doc.text().contains(Command::Context.as_ref()));
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    let start = app.main.pane.doc.text().find("Body").unwrap();
    app.main.pane.selection = Some(start..start + "Body".len());
    key(&mut app, KeyCode::F(3));
    draw(&mut app, 100, 24);
    assert!(app.main.pane.doc.text().contains("System prompt"));
    let transcript = app.main.pane.doc.text();
    assert!(transcript.contains("Extra prompt") && transcript.contains("More context"));
    assert_eq!(transcript.matches("task").count(), 1);
    assert_eq!(app.main.pane.selected(), Some("Body"));
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    draw(&mut app, 60, 24);
    assert_eq!(MARKDOWN_PARSES.get(), 1);
}

#[test]
fn reading_history_defers_offscreen_deltas_until_the_live_block_is_visible() {
    let mut app = App::default();
    let tree = running(&"History\n".repeat(80), 0);
    present(&mut app, &tree, Some((1, "Start")));
    draw(&mut app, 100, 24);
    key(&mut app, KeyCode::Home);
    draw(&mut app, 100, 24);
    MARKDOWN_PARSES.set(0);
    for text in ["Start **more", "Start **more**"] {
        present(&mut app, &tree, Some((1, text)));
        draw(&mut app, 100, 24);
    }
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    assert_eq!(app.main.pane.scroll.top, 0);
    key(&mut app, KeyCode::End);
    let frame = draw(&mut app, 100, 24);
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    assert!(line(&frame, app.screen.main.bottom() - 1).contains("Start more"));
}

#[test]
fn local_scrollbars_and_splitter_do_not_scroll_the_root() {
    let mut app = App::default();
    key(&mut app, KeyCode::F(7));
    let tree = running(&"Text\n".repeat(100), 35);
    present(&mut app, &tree, None);
    draw(&mut app, 110, 25);
    let layer = app.sidebar.layers[0].area;
    let root_top = app.main.pane.scroll.top;
    assert!(root_top > 60);
    mouse(&mut app, MouseEventKind::ScrollDown, layer.x + 3, layer.y);
    assert_eq!(app.sidebar.layers[0].list.scroll.top, 3);
    assert_eq!(app.sidebar.layers[1].list.scroll.top, 0);
    mouse(&mut app, DOWN, layer.right() - 1, layer.bottom() - 1);
    mouse(&mut app, DRAG, layer.right() - 1, layer.y);
    mouse(&mut app, UP, layer.right() - 1, layer.y);
    assert_eq!(app.sidebar.layers[0].list.scroll.top, 0);
    let divider = app.sidebar.stack.dividers[0];
    mouse(&mut app, DOWN, divider.x + 3, divider.y);
    mouse(&mut app, DRAG, divider.x + 3, divider.y + 4);
    mouse(&mut app, UP, divider.x + 3, divider.y + 4);
    draw(&mut app, 110, 25);
    assert_eq!(app.sidebar.layers[0].area.height, layer.height + 4);
    assert_eq!(app.main.pane.scroll.top, root_top);
    let area = app.screen.main;
    mouse(&mut app, DOWN, area.right() - 1, area.y);
    assert_eq!(app.main.pane.scroll.top, 0);
    mouse(&mut app, DRAG, area.right() - 1, area.bottom() + 2);
    assert_eq!(app.main.pane.scroll.top, root_top);
}

#[test]
fn drag_highlights_and_copies_wide_text_in_both_directions_and_selects_words() {
    let mut app = App::default();
    let tree = running("ＯＫ example ＡＢ\nＮＥＷ", 0);
    present(&mut app, &tree, None);
    draw(&mut app, 100, 22);
    let a = app.screen.main;
    let y = a.y + 1;
    let x = a.x + 1;
    mouse(&mut app, DOWN, x + 1, y);
    mouse(&mut app, DRAG, x + 3, y);
    mouse(&mut app, UP, x + 3, y);
    let buffer = draw(&mut app, 100, 22);
    assert_eq!(buffer[(x, y)].bg, SELECTED.bg.unwrap());
    assert_eq!(buffer[(x + 3, y)].bg, SELECTED.bg.unwrap());
    assert_ne!(buffer[(x + 4, y)].bg, SELECTED.bg.unwrap());
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("ＯＫ".into()));
    mouse(&mut app, DOWN, x + 2, y + 1);
    mouse(&mut app, DRAG, x + 5, y);
    mouse(&mut app, UP, x + 5, y);
    assert_eq!(
        ctrl(&mut app, 'c'),
        Action::Copy("example ＡＢ\nＮＥ".into())
    );
    for _ in 0..2 {
        mouse(&mut app, DOWN, x + 7, y);
        mouse(&mut app, UP, x + 7, y);
    }
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("example".into()));
    mouse(&mut app, DOWN, x + 7, y);
    mouse(&mut app, UP, x + 7, y);
    assert_eq!(
        ctrl(&mut app, 'c'),
        Action::Copy("ＯＫ example ＡＢ".into())
    );
    key(&mut app, KeyCode::Esc);
    assert!(app.main.pane.selected().is_none());
}

#[test]
fn selection_can_extend_beyond_the_viewport_and_reading_pauses_follow() {
    let mut app = App::default();
    let tree = running("Start", 0);
    let long = (0..50).map(|i| format!("Line{i}\n\n")).collect::<String>();
    present(&mut app, &tree, Some((1, &long)));
    draw(&mut app, 100, 20);
    key(&mut app, KeyCode::Home);
    let area = app.screen.main;
    mouse(&mut app, DOWN, area.x, area.y);
    mouse(&mut app, DRAG, area.x + 5, area.bottom());
    for _ in 0..5 {
        assert!(app.tick());
    }
    mouse(&mut app, UP, area.x + 5, area.bottom());
    let Some(text) = app.main.pane.selected() else {
        panic!()
    };
    assert!(text.starts_with("Start"));
    assert!(text.lines().count() > area.height.into());
    let top = app.main.pane.scroll.top;
    present(&mut app, &tree, Some((1, &format!("{long}more"))));
    draw(&mut app, 100, 20);
    assert_eq!(top, app.main.pane.scroll.top);
    key(&mut app, KeyCode::End);
    assert!(app.main.pane.scroll.follow);
}

#[tokio::test]
async fn mod_tabs_and_local_scroll_use_only_the_chosen_mod() {
    use serde_json::json;
    use std::fs;
    use tempfile::TempDir;
    use topic::Allocator;
    use utils::dirs::AppDirs;
    let tmp = TempDir::new().unwrap();
    let dirs = AppDirs::under(tmp.path());
    for i in 0..24 {
        let name = format!("mod{i:02}");
        let dir = dirs.mod_root(&name);
        fs::create_dir_all(dir.join("prompts")).unwrap();
        fs::write(dir.join("mod.json"), json!({"name":name,"version":"2","default_enabled":true,"description":format!("Description {i}")}).to_string()).unwrap();
        fs::write(dir.join("prompts").join(format!("{i}.md")), "body").unwrap();
    }
    let mut allocator = Allocator::open(dirs, Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let mut app = App::default();
    app.update(Update::Resources(
        Catalog {
            snapshot: topic.snapshot().await.unwrap(),
        },
        Refresh::Sync,
    ));
    key(&mut app, KeyCode::F(7));
    draw(&mut app, 110, 24);
    let a = app.sidebar.layers[1].area;
    mouse(&mut app, MouseEventKind::ScrollDown, a.x, a.y);
    assert_eq!(app.sidebar.layers[1].list.scroll.top, 3);
    assert_eq!(app.sidebar.layers[0].list.scroll.top, 0);
    mouse(&mut app, DOWN, a.x + 2, a.y + 1);
    draw(&mut app, 110, 24);
    let popup = app.popup.as_ref().unwrap();
    assert!(popup.transcript.pane.doc.text().contains("Description 4"));
    let tab = popup.tabs[2];
    mouse(&mut app, DOWN, tab.x, tab.y);
    draw(&mut app, 110, 24);
    let page = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(page.contains("4.md") && !page.contains("5.md"));
    key(&mut app, KeyCode::Tab);
    draw(&mut app, 110, 24);
    assert!(
        app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .contains("Enabled for new topics")
    );
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.sidebar.layers[1].list.scroll.top, 3);
    allocator.shutdown().await;
}

#[test]
fn mod_tabs_wrap_without_covering_the_content_or_losing_click_targets() {
    let mut app = App::default();
    app.open(Dialog::Module("demo".to_owned()));
    for (width, height) in [(20, 6), (28, 10), (40, 14), (48, 18), (80, 24)] {
        let frame = draw(&mut app, width, height);
        let popup = app.popup.as_ref().unwrap();
        assert!(!popup.body.is_empty());
        let labels = ["Info", "Models", "Resources"];
        assert_eq!(popup.tabs.len(), labels.len());
        for (tab, label) in popup.tabs.iter().zip(labels) {
            assert!(tab.bottom() <= popup.body.y);
            assert!(tab.width >= label.width() as u16);
            assert!(line(&frame, tab.y).contains(label));
        }
        let tab = popup.tabs[1];
        mouse(&mut app, DOWN, tab.x, tab.y);
        let frame = draw(&mut app, width, height);
        let popup = app.popup.as_ref().unwrap();
        assert!(line(&frame, popup.body.y).contains("No models"));
    }
}

#[test]
fn management_and_mod_tabs_toggle_the_right_resource_and_show_feedback_in_place() {
    let id = |source: &str| ModelId {
        source: source.into(),
        name: "chat".into(),
    };
    let tmp = tempfile::tempdir().unwrap();
    let packages = ["one", "two"].map(|name| {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join(module::MOD_MANIFEST),
            json!({"name":name,"version":"1","default_enabled":true}).to_string(),
        )
        .unwrap();
        ModPackage::open(&dir).unwrap().unwrap()
    });
    let catalog = |first: bool, second: bool| {
        let mut catalog = Catalog::default();
        catalog.snapshot.installed = packages.to_vec();
        for package in &packages {
            let source = package.name();
            if source == "one" && !first {
                continue;
            }
            catalog.snapshot.enabled_mods.insert(source.to_owned());
            catalog.snapshot.models.push(ModelInfo {
                provider: "test_host".into(),
                unavailable_reason: None,
                id: id(source),
                description: format!("Description {source}"),
                context_window: None,
                adapter: AdapterType::OpenAICompletion,
                enabled: source == "one" || second,
                available: source != "two",
            });
        }
        catalog
    };
    let mut app = App::default();
    app.update(Update::Resources(catalog(true, true), Refresh::Sync));
    key(&mut app, KeyCode::F(2));
    draw(&mut app, 98, 24);
    assert_eq!(key(&mut app, KeyCode::Char(' ')), Action::None);
    assert!(app.management.is_some());
    let frame = draw(&mut app, 98, 24);
    assert!(
        (0..24)
            .any(|y| line(&frame, y)
                .contains("Disabling one leaves this topic without a chat model"))
    );
    key(&mut app, KeyCode::Left);
    let action = key(&mut app, KeyCode::Enter);
    assert_eq!(
        action,
        Action::Request(Request::SetEnabled(Resource::Mod("one".to_owned()), false))
    );
    assert!(app.notice.is_none());
    app.update(Update::Resources(
        catalog(false, true),
        Refresh::Selection(Resource::Mod("one".to_owned())),
    ));
    let frame = draw(&mut app, 98, 24);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.bottom() - 2).contains("No chat models"));
    assert!(line(&frame, popup.body.y).contains("○ one"));
    let area = popup.body;
    assert_eq!(
        mouse(&mut app, DOWN, area.x + 2, area.y),
        Action::Request(Request::SetEnabled(Resource::Mod("one".to_owned()), true))
    );
    app.update(Update::Resources(
        catalog(true, true),
        Refresh::Selection(Resource::Mod("one".to_owned())),
    ));
    let frame = draw(&mut app, 98, 24);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.bottom() - 2).contains("Updated"));
    assert!(line(&frame, popup.body.y).contains("✓ one"));
    let tab = popup.tabs[1];
    mouse(&mut app, DOWN, tab.x + 1, tab.y);
    let frame = draw(&mut app, 98, 24);
    let area = app.popup.as_ref().unwrap().body;
    assert!(line(&frame, area.y).contains("one/chat"));
    assert!(line(&frame, area.y + 1).contains("Unavailable"));
    key(&mut app, KeyCode::Down);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::SetEnabled(Resource::Model(id("two")), false))
    );
    app.update(Update::Resources(
        catalog(true, false),
        Refresh::Selection(Resource::Model(id("two"))),
    ));
    let frame = draw(&mut app, 98, 24);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.bottom() - 2).contains("Updated"));
    assert!(line(&frame, popup.body.y + 1).contains("○ two/chat"));
    assert!(line(&frame, popup.body.bottom() + 1).contains("Description two"));
    key(&mut app, KeyCode::Esc);
    app.open(Dialog::Module("two".to_owned()));
    key(&mut app, KeyCode::Tab);
    let frame = draw(&mut app, 98, 24);
    let area = app.popup.as_ref().unwrap().body;
    assert!(line(&frame, area.y).contains("chat"));
    assert_eq!(
        mouse(&mut app, DOWN, area.x + 3, area.y),
        Action::Request(Request::SetEnabled(Resource::Model(id("two")), true))
    );
    app.update(Update::Resources(
        catalog(true, true),
        Refresh::Selection(Resource::Model(id("two"))),
    ));
    let frame = draw(&mut app, 98, 24);
    let bottom = app.popup.as_ref().unwrap().area.bottom() - 2;
    assert!(line(&frame, bottom).contains("Invalid config"));
    assert!(line(&frame, area.y).contains("✓ chat"));
    app.update(Update::Notice("Update failed".into()));
    let frame = draw(&mut app, 98, 24);
    assert!(line(&frame, bottom).contains("Update failed"));
    assert_eq!(app.notice.as_ref().unwrap().color, RED);
}

#[test]
fn small_terminal_and_resize_keep_the_sidebar_accessible() {
    let mut app = App::default();
    let tree = running("Ｗｉｄｅ", 2);
    present(&mut app, &tree, None);
    for (w, h) in [
        (1, 1),
        (19, 6),
        (20, 6),
        (34, 10),
        (67, 18),
        (68, 20),
        (180, 48),
    ] {
        draw(&mut app, w, h);
        key(&mut app, KeyCode::F(1));
        draw(&mut app, w, h);
        key(&mut app, KeyCode::Esc);
    }
    let frame = draw(&mut app, 52, 15);
    assert!(line(&frame, 1).contains("Ｗｉｄｅ"));
    assert!(app.screen.sidebar.is_empty());
    key(&mut app, KeyCode::F(7));
    draw(&mut app, 52, 15);
    assert!(!app.screen.sidebar.is_empty());
    let tree = app.sidebar.layers[0].area;
    mouse(&mut app, DOWN, tree.x + 2, tree.y + 1);
    draw(&mut app, 52, 15);
    assert!(matches!(app.popup.unwrap().kind, Dialog::Node(2)));
}

#[test]
fn live_selection_stays_on_the_same_text_through_completion_and_reflow() {
    let mut app = App::default();
    let mut tree = running("task", 0);
    present(&mut app, &tree, Some((1, "Delayed **text**")));
    draw(&mut app, 110, 24);
    let doc = &app.main.pane.doc;
    let start = doc.text().find("text").unwrap();
    let (row, col) = doc.position(start);
    let x = app.screen.main.x + col as u16;
    let y = app.screen.main.y + row as u16;
    mouse(&mut app, DOWN, x, y);
    mouse(&mut app, DRAG, x + 3, y);
    mouse(&mut app, UP, x + 3, y);
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("text".into()));
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("Delayed **text** Done")],
        )),
        plan: None,
    });
    present(&mut app, &tree, None);
    draw(&mut app, 110, 24);
    assert_eq!(app.copy(), Action::Copy("text".into()));
    draw(&mut app, 54, 20);
    assert_eq!(app.copy(), Action::Copy("text".into()));
}

#[test]
fn denying_a_fork_keeps_the_inherited_history_in_the_open_popup() {
    use agent::tools::CallOptions;
    let mut app = App::default();
    let mut tree = running("Inherited task", 0);
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("Inherited result")],
        )),
        plan: None,
    });
    tree.reduce(event::Event::Enqueue {
        config: None,
        node: None,
        input: Message::new(Role::User, vec![Content::new_text("task")]),
    });
    tree.reduce(event::Event::Completed {
        job: 2,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_tool_req("call", "model", Some("{}"))],
        )),
        plan: Some(Plan {
            steps: vec![Step::Spawn(
                Spawn::new(
                    ToolId::model("demo", "model"),
                    "call",
                    json!([Content::new_text("Approval task")]),
                    CallOptions {
                        fork: true,
                        approval: true,
                        ..Default::default()
                    },
                )
                .unwrap(),
            )],
        }),
    });
    present(&mut app, &tree, None);
    assert!(app.approvals.visible());
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(key(&mut app, KeyCode::Char('y')), Action::None);
    assert_eq!(key(&mut app, KeyCode::Char('n')), Action::None);
    assert_eq!(key(&mut app, KeyCode::Esc), Action::None);
    present(&mut app, &tree, None);
    assert!(app.approvals.visible());
    app.open(Dialog::Node(2));
    draw(&mut app, 110, 24);
    assert!(
        app.popup
            .as_ref()
            .unwrap()
            .transcript
            .pane
            .doc
            .text()
            .contains("Inherited result")
    );
    assert!(app.approvals.visible());
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Decide {
            id: app.current.approvals[0].id.clone(),
            allow: false
        })
    );
    tree.reduce(event::Event::Deny {
        node: 2,
        call_id: "call".into(),
        reason: "rejected".into(),
    });
    present(&mut app, &tree, None);
    draw(&mut app, 110, 24);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(text.contains("Inherited result"));
    assert!(text.contains("Approval task"));
    assert!(text.contains("rejected"));
}

#[test]
fn multiline_input_scrolls_and_can_be_edited_after_dragging_the_thumb() {
    let mut app = App::default();
    let original = (0..20)
        .map(|i| format!("Line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.event(Event::Paste(original.clone()));
    draw(&mut app, 110, 30);
    let input = app.screen.input;
    assert_eq!(app.editor.scroll.top, 14);
    mouse(&mut app, MouseEventKind::ScrollUp, input.x, input.y);
    draw(&mut app, 110, 30);
    assert_eq!(app.editor.scroll.top, 11);
    mouse(&mut app, DOWN, input.right() - 1, input.y);
    mouse(&mut app, UP, input.right() - 1, input.y);
    draw(&mut app, 110, 30);
    assert_eq!(app.editor.scroll.top, 0);
    mouse(&mut app, DOWN, input.x, input.y);
    mouse(&mut app, DRAG, input.x + 4, input.y);
    assert_eq!(
        mouse(&mut app, UP, input.x + 4, input.y),
        Action::Copy("Line0".into())
    );
    key(&mut app, KeyCode::Char('A'));
    assert_eq!(app.editor.value, original.replacen("Line0", "A", 1));
}

#[test]
fn failed_reply_is_distinguishable_from_success() {
    let mut failed = running("example", 0);
    failed.reduce(event::Event::Failed {
        node: 1,
        job: Some(1),
        error: "same".into(),
    });
    let mut good = running("example", 0);
    good.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_text("same")],
        )),
        plan: None,
    });
    let mut a = App::default();
    let mut b = App::default();
    present(&mut a, &failed, None);
    present(&mut b, &good, None);
    let failure_frame = draw(&mut a, 80, 20);
    let success_frame = draw(&mut b, 80, 20);
    assert!(
        failure_frame != success_frame,
        "distinguish failed and successful replies with the same text"
    );
}

#[test]
fn incomplete_tool_batches() {
    use agent::context::StopReason;
    let turn = TurnId::generate();
    let ctx = |data| Context::new(1, turn.clone(), data);
    let request = |id: &str, name: &str| {
        ctx(Kind::message_with(
            Message::new(
                Role::Assistant,
                vec![Content::new_tool_req(id, name, Some("{}"))],
            ),
            StopReason::ToolCalls,
        ))
    };
    let history = fold([
        ctx(Kind::Spawn {
            parent: None,
            data: None,
        }),
        ctx(Kind::message(Message::new(
            Role::User,
            vec![Content::new_text("test")],
        ))),
        request("a", "old_tool"),
        request("b", "new_tool"),
        ctx(Kind::message(Message::new(
            Role::Tool,
            vec![Content::new_tool_result("a", json!("unmatched"))],
        ))),
    ]);
    assert_eq!(history[0].contexts().len(), 4);
    let mut app = App::default();
    app.update(Update::Current(Current {
        id: "x".into(),
        view: View {
            nodes: Arc::new(history),
            ..Default::default()
        },
        ..Default::default()
    }));
    draw(&mut app, 80, 20);
    let text = app.main.pane.doc.text();
    assert!(
        text.contains("▸ Unmatched output\n  unmatched") && !text.contains("▸ a "),
        "{text}"
    );
}

#[test]
fn late_session_list_does_not_replace_newer_panel() {
    let mut app = App::default();
    assert_eq!(
        command(&mut app, "/resume"),
        Action::Request(Request::List(1))
    );
    key(&mut app, KeyCode::F(1));
    draw(&mut app, 80, 20);
    assert!(matches!(app.popup.as_ref().unwrap().kind, Dialog::Help));
    app.update(Update::Sessions(1, Ok(vec![])));
    assert!(matches!(app.popup.as_ref().unwrap().kind, Dialog::Help));
}

#[test]
fn title_suffix_is_searchable() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("example.jsonl");
    let turn = TurnId::generate();
    let mut log = agent::log::Log::open(&path);
    log.append(&Context::new(
        1,
        turn.clone(),
        Kind::Spawn {
            parent: None,
            data: None,
        },
    ))
    .unwrap();
    log.append(&Context::new(
        1,
        turn,
        Kind::message(Message::new(
            Role::User,
            vec![Content::new_text(format!("{}needle", "a".repeat(80)))],
        )),
    ))
    .unwrap();
    let mut app = App::default();
    let row = crate::backend::SessionRow::from(topic::SessionInfo {
        id: "example".to_owned(),
        path,
        modified_ms: 0,
        open: false,
    });
    app.open(Dialog::Sessions(vec![row]));
    app.event(Event::Paste("needle".into()));
    let frame = draw(&mut app, 100, 20);
    assert!(
        !(0..20).any(|r| line(&frame, r).contains("No matches")),
        "cannot find title after character 80"
    );
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Resume("example".to_owned()))
    );
}

#[test]
fn pending_tool_stream_becomes_one_final_card_in_both_views() {
    let mut app = App::default();
    let mut tree = running("task", 0);
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![Content::new_tool_req("a", "read", Some("{}"))],
        )),
        plan: Some(Plan {
            steps: vec![tool_step("a")],
        }),
    });
    present(&mut app, &tree, None);
    app.current.view.live.insert(
        2,
        Stream {
            output: "first\nlast line".into(),
            truncated: true,
            ..Default::default()
        },
    );
    draw(&mut app, 100, 30);
    let text = app.main.pane.doc.text();
    assert!(text.contains("▸ read\n… last line"), "{text}");
    assert!(app.main.animated());
    toggle_result(&mut app, 1);
    draw(&mut app, 100, 30);
    let text = app.main.pane.doc.text();
    assert!(text.contains("last 64 KiB") && text.contains("first\nlast line"));
    app.open(Dialog::Node(2));
    draw(&mut app, 100, 30);
    let popup = app.popup.as_ref().unwrap();
    let text = popup.transcript.pane.doc.text();
    assert_eq!(text.matches("last line").count(), 1, "{text}");
    let row = popup
        .transcript
        .pane
        .doc
        .position(text.find("▸ read").unwrap())
        .0;
    let x = popup.body.x;
    let y = popup.body.y + row as u16;
    mouse(&mut app, DOWN, x, y);
    let frame = draw(&mut app, 100, 30);
    assert!(line(&frame, y + 1).contains("Args  "));
    tree.reduce(event::Event::Completed {
        job: 2,
        node: 2,
        result: Kind::message(Message::new(
            Role::Tool,
            vec![Content::new_tool_result("a", json!("complete\noutput"))],
        )),
        plan: None,
    });
    present(&mut app, &tree, None);
    draw(&mut app, 100, 30);
    for doc in [
        &app.main.pane.doc,
        &app.popup.as_ref().unwrap().transcript.pane.doc,
    ] {
        let text = doc.text();
        assert_eq!(text.matches("complete\noutput").count(), 1, "{text}");
        assert!(text.contains("▾ read"), "{text}");
        assert!(
            !text.contains("Unmatched")
                && !text.contains("last line")
                && !text.contains("Done")
                && text.matches("▾ read").count() == 1
        );
    }
}

#[test]
fn parallel_results_match_by_id_within_their_own_batch() {
    let mut app = App::default();
    let mut tree = running("task", 0);
    tree.reduce(event::Event::Completed {
        job: 1,
        node: 1,
        result: Kind::message(Message::new(
            Role::Assistant,
            vec![
                Content::new_tool_req("a", "one", Some("{}")),
                Content::new_tool_req("b", "two", Some("{}")),
            ],
        )),
        plan: Some(Plan {
            steps: vec![tool_step("a"), tool_step("b")],
        }),
    });
    for (node, id, value) in [(3, "b", "second"), (2, "a", "first")] {
        tree.reduce(event::Event::Completed {
            node,
            job: node as _,
            result: Kind::message(Message::new(
                Role::Tool,
                vec![Content::new_tool_result(id, json!(value))],
            )),
            plan: None,
        });
        present(&mut app, &tree, None);
        draw(&mut app, 90, 26);
        let text = app.main.pane.doc.text();
        assert!(text.contains("▸ two\n  second"), "{text}");
    }
    let text = app.main.pane.doc.text();
    assert!(text.contains("▸ one\n  first\n▸ two"), "{text}");
}

#[test]
fn session_queries_only_open_for_the_latest_request() {
    let mut app = App::default();
    assert_eq!(
        command(&mut app, "/resume"),
        Action::Request(Request::List(1))
    );
    assert_eq!(
        command(&mut app, "/resume"),
        Action::Request(Request::List(2))
    );
    app.update(Update::Sessions(1, Err("obsolete error".into())));
    assert!(app.popup.is_none() && app.notice.is_none());
    app.update(Update::Sessions(2, Ok(vec![])));
    assert!(matches!(
        app.popup.as_ref().map(|p| &p.kind),
        Some(Dialog::Sessions(_))
    ));
    key(&mut app, KeyCode::Esc);
    assert_eq!(
        command(&mut app, "/resume"),
        Action::Request(Request::List(3))
    );
    key(&mut app, KeyCode::Esc);
    app.update(Update::Sessions(3, Ok(vec![])));
    assert!(app.popup.is_none());
}

#[test]
fn unknown_reason_does_not_claim_medium_in_the_status_line() {
    let mut app = App::default();
    let mut catalog = Catalog::default();
    catalog
        .snapshot
        .config
        .insert(Reason::KEY.into(), json!("future"));
    app.update(Update::Resources(catalog, Refresh::Sync));
    let screen = draw(&mut app, 80, 20);
    assert!(line(&screen, app.screen.models.y).contains("unknown"));
    assert!(line(&screen, 19).contains("Unknown effort"));
}

#[test]
fn cancellation_reports_distinguish_outcomes_and_targets() {
    use agent::handler::{CancelReport, CancelStatus};
    let mut app = App::default();
    for (status, text) in [
        (CancelStatus::Idle, "No active task"),
        (CancelStatus::NotFound, "Task not found"),
        (CancelStatus::AlreadyFinished, "Already finished"),
        (CancelStatus::Cancelled, "Cancellation requested"),
    ] {
        let report = CancelReport {
            status,
            target: Some(12),
            cancelled: vec![],
        };
        app.update(Update::Cancelled(Current::default(), report));
        let screen = draw(&mut app, 80, 20);
        assert!(line(&screen, 19).contains(&format!("{text} · #12")));
    }
}

#[test]
fn repeated_call_ids_do_not_share_results_across_turns() {
    let mut log = Vec::new();
    for (index, value) in ["first", "second"].into_iter().enumerate() {
        let turn = TurnId::generate();
        let mut push = |data| log.push(Context::new(1, turn.clone(), data));
        if index == 0 {
            push(Kind::Spawn {
                parent: None,
                data: None,
            })
        }
        push(Kind::message(Message::new(
            Role::User,
            vec![Content::new_text("check")],
        )));
        push(Kind::message_with(
            Message::new(
                Role::Assistant,
                vec![Content::new_tool_req("shared", value, Some("{}"))],
            ),
            agent::context::StopReason::ToolCalls,
        ));
        push(Kind::message(Message::new(
            Role::Tool,
            vec![Content::new_tool_result(
                "shared",
                json!(format!("{value} output")),
            )],
        )));
    }
    let mut app = App::default();
    app.update(Update::Current(Current {
        view: View {
            nodes: Arc::new(fold(log)),
            ..View::default()
        },
        ..Current::default()
    }));
    draw(&mut app, 80, 24);
    let text = app.main.pane.doc.text();
    assert!(text.contains("▸ first\n  first output"), "{text}");
    assert!(text.contains("▸ second\n  second output"), "{text}");
}
