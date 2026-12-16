mod approvals;
mod management;
mod reasoning;

use super::command::Command;
use super::dialog::Dialog;
use super::layout::Focus;
use super::theme::{BG, MINT, RED, SELECTED};
use super::{Action, App};
use crate::backend::{Catalog, Current, Request, Resource, Stream, Update, View};
use crate::logging::Entry;
use agent::block::Block;
use agent::context::{Context, ModelId};
use agent::log::fold;
use agent::tree::event;
use agent::tree::{Plan, Spawn, SpawnTarget, Step, Tree};
use ai::{Content, Message, Role, Usage};
use chrono::NaiveTime;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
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
        .draw(|frame| app.draw(frame))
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
    let mut tree = Tree::new(broadcast::channel(64).0);
    tree.reduce(event::Event::Enqueue {
        node: None,
        input: Message::new(Role::User, vec![Content::new_text(text)]),
    });
    if children > 0 {
        let steps = (0..children)
            .map(|i| {
                Step::Spawn(Spawn {
                    tool: format!("child{i}"),
                    options: Default::default(),
                    target: SpawnTarget::Model {
                        call_id: Some(format!("call{i}")),
                        input: vec![Content::new_text("子任务")],
                    },
                })
            })
            .collect();
        tree.reduce(event::Event::Completed {
            node: 1,
            job: 1,
            result: Message::new(Role::Assistant, vec![Content::new_text("根节点等待")]),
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
fn usage_bar_switches_between_net_and_window_without_counting_inherited_messages() {
    let id = |source: &str| ModelId {
        source: source.into(),
        name: "chat".into(),
    };
    let catalog = |window: Option<&str>| {
        let mut catalog = Catalog::default();
        for (source, capacity) in [("other", Some("1m")), ("root", window), ("ocr", None)] {
            catalog.snapshot.models.push(ModelInfo {
                unavailable_reason: None,
                id: id(source),
                enabled: true,
                available: true,
                description: String::new(),
                is_llm: source != "ocr",
                context_window: capacity.map(str::to_owned),
            });
        }
        catalog
    };
    let user = |node| {
        Context::message(
            node,
            Message::new(Role::User, vec![Content::new_text("task")]),
        )
    };
    let reply = |question: &Context, input, reads, output| {
        let mut answer = Message::new(Role::Assistant, vec![Content::new_text("answer")]);
        answer.meta.usage = Some(Usage {
            input_tokens: input,
            output_tokens: output,
            cached_input_tokens: Some(reads),
            cache_write_tokens: Some(100),
        });
        let mut entry = Context::message(question.node, answer);
        if let agent::context::Kind::Message { model, .. } = &mut entry.data {
            *model = Some(agent::context::ModelRun {
                id: id(match question.node {
                    1 => "root",
                    4 => "ocr",
                    _ => "other",
                }),
                is_llm: question.node != 4,
            });
        }
        entry.parent_id = Some(question.id.clone());
        entry
    };
    let first = user(1);
    let next = user(1);
    let mut log = vec![
        Context::spawn(1, None, None),
        Context::select(1, id("root")),
        first.clone(),
        reply(&first, 8000, 0, 500),
        next.clone(),
        reply(&next, 10000, 8000, 1000),
    ];
    for (node, model) in [(2, "other"), (3, "other"), (4, "ocr")] {
        let question = user(node);
        log.extend([
            Context::spawn(node, Some(1), None),
            Context::select(node, id(model)),
            Context::fork(node, 1, &next.id),
            question.clone(),
            reply(&question, 4000, 3000, 300),
        ]);
    }
    let mut app = App::default();
    app.update(Update::Resources(catalog(None), None));
    app.update(Update::Current(Current {
        id: "test".into(),
        view: View {
            nodes: Arc::new(fold(log)),
            ..View::default()
        },
        ..Current::default()
    }));
    let frame = draw(&mut app, 100, 28);
    let hit = app.screen.usage;
    assert_eq!(hit.y + 1, app.screen.input_box.y);
    let bar = line(&frame, hit.y);
    assert!(bar.contains("实际消耗 11500"), "{bar}");
    assert!(!bar.contains(['↑', '↓', '%', 'Σ']));
    mouse(&mut app, DOWN, hit.x, hit.y);
    draw(&mut app, 100, 28);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    for value in [
        "总量  19500",
        "缓存命中率  44.4%",
        "未缓存输入  10000",
        "缓存读取  8000",
        "输出  1500",
        "输入 8000    输出 600",
    ] {
        assert!(text.contains(value), "{value} missing from {text}");
    }
    key(&mut app, KeyCode::Esc);
    app.update(Update::Resources(catalog(Some("100Kb")), None));
    let frame = draw(&mut app, 100, 28);
    let bar = line(&frame, app.screen.usage.y);
    assert!(bar.contains("↑10k ↓1k │ 11%/100k │ Σ 19.5k"), "{bar}");
    let narrow = draw(&mut app, 20, 10);
    assert!(line(&narrow, app.screen.usage.y).contains("Σ 19.5k"));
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
            .contains("上下文剩余约 89000 / 100000")
    );
    app.update(Update::Current(Current::default()));
    draw(&mut app, 100, 28);
    assert!(app.screen.usage.is_empty());
    assert!(app.popup.is_none());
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
    draw(&mut app, 90, 25);
    let menu = app.screen.menu;
    assert_eq!(
        mouse(&mut app, DOWN, menu.x + 3, menu.y + 1),
        Action::Request(Request::New)
    );
    app.event(Event::Paste("中文\n任务".into()));
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Send("中文\n任务".into()))
    );
}

#[test]
fn slash_menu_exposes_shortcuts_and_replaces_the_static_footer() {
    let mut app = App::default();
    let frame = draw(&mut app, 120, 32);
    let screen = (0..32).map(|y| line(&frame, y)).collect::<String>();
    assert!(!screen.contains("Enter 发送") && !screen.contains("缓存 0"));
    assert!(!line(&frame, app.screen.input_box.y).contains("任务"));
    assert_eq!(app.screen.input_box.bottom(), app.screen.logs.y);
    key(&mut app, KeyCode::Char('/'));
    let frame = draw(&mut app, 120, 32);
    let menu = app.screen.menu;
    let rows: Vec<_> = (menu.y..menu.bottom()).map(|y| line(&frame, y)).collect();
    for (name, shortcut) in [
        ("/help", "F1"),
        ("/mods", "F2"),
        ("/context", "F3"),
        ("/logs", "F4"),
        ("/sidebar", "Ctrl+B"),
        ("/cancel", "Esc"),
        ("/cancel", "Ctrl+X"),
        ("/copy", "Ctrl+C"),
        ("/quit", "Ctrl+D"),
        ("/quit", "Ctrl+C"),
    ] {
        assert!(
            rows.iter()
                .any(|row| row.contains(name) && row.contains(shortcut)),
            "missing {name} or {shortcut} in {rows:?}"
        );
    }
}

#[test]
fn command_menu_leaves_the_conversation_visible_and_supports_paging_and_narrow_keys() {
    let mut app = App::default();
    present(&mut app, &running("上文", 0), None);
    key(&mut app, KeyCode::Char('/'));
    let frame = draw(&mut app, 110, 30);
    assert_eq!(app.screen.menu.width, app.screen.input_box.width);
    assert!(app.screen.menu.height <= 15);
    assert!(line(&frame, app.screen.main.y).contains("上文"));
    let page = app.screen.menu.height - 2;
    key(&mut app, KeyCode::PageDown);
    assert_eq!(app.editor.choice, usize::from(page));
    key(&mut app, KeyCode::PageUp);
    assert_eq!(app.editor.choice, 0);
    let frame = draw(&mut app, 20, 12);
    let y = app.screen.menu.y + 1;
    assert!(line(&frame, y).contains("/help") && line(&frame, y).contains("F1"));
    key(&mut app, KeyCode::Char('s'));
    let frame = draw(&mut app, 20, 12);
    let y = app.screen.menu.y + 1;
    assert!(line(&frame, y).contains("Ctrl+B"));
    key(&mut app, KeyCode::F(1));
    draw(&mut app, 110, 30);
    assert!(app.screen.menu.is_empty());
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
    assert!(text.contains("2 秒") && text.contains("强制退出"));
    assert!(text.contains("/approvals") && text.contains("Esc 稍后"));
    assert!(!text.contains("/deny") && !text.contains("/approve "));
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
fn typing_returns_to_the_draft_from_main_and_sidebar_without_losing_the_first_key() {
    let mut app = App::default();
    present(&mut app, &running("原文", 0), None);
    app.event(Event::Paste("保留".into()));
    draw(&mut app, 108, 25);
    let area = app.screen.main;
    mouse(&mut app, DOWN, area.x, area.y);
    mouse(&mut app, UP, area.x, area.y);
    assert_eq!(app.focus, Focus::Main);
    key(&mut app, KeyCode::Char('中'));
    assert_eq!(app.focus, Focus::Input);
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, Focus::Layer(0));
    key(&mut app, KeyCode::Char('A'));
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::Send("保留中A".into()))
    );
}

#[test]
fn sidebar_toggle_gives_space_to_the_transcript_and_works_on_narrow_terminals() {
    let mut app = App::default();
    present(&mut app, &running("任务", 2), None);
    draw(&mut app, 104, 25);
    let w = app.screen.main.width;
    let sidebar = app.screen.sidebar.width;
    key(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'b');
    draw(&mut app, 104, 25);
    assert!(app.screen.sidebar.is_empty());
    assert_eq!(app.screen.main.width, w + sidebar);
    assert_eq!(app.focus, Focus::Input);
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, Focus::Main);
    command(&mut app, "/sidebar");
    draw(&mut app, 104, 25);
    assert_eq!(app.screen.sidebar.width, sidebar);
    draw(&mut app, 45, 18);
    command(&mut app, "/sidebar");
    draw(&mut app, 45, 18);
    assert_eq!(app.screen.sidebar.width, 45);
    ctrl(&mut app, 'b');
    draw(&mut app, 45, 18);
    assert!(app.screen.sidebar.is_empty());
    assert_eq!(app.focus, Focus::Input);
}

#[test]
fn escape_cancels_the_main_task_while_popup_escape_only_closes() {
    let mut app = App::default();
    present(&mut app, &running("任务", 1), None);
    key(&mut app, KeyCode::F(1));
    assert_eq!(key(&mut app, KeyCode::Esc), Action::None);
    assert!(app.popup.is_none());
    assert_eq!(
        command(&mut app, "/cancel"),
        Action::Request(Request::CancelTask)
    );
    app.event(Event::Paste("未发送的草稿".into()));
    key(&mut app, KeyCode::Tab);
    assert_eq!(
        key(&mut app, KeyCode::Esc),
        Action::Request(Request::CancelTask)
    );
    assert_eq!(app.editor.value, "未发送的草稿");
    assert_eq!(app.focus, Focus::Input);
}

#[test]
fn two_interrupts_quit_even_in_a_popup_but_a_single_interrupt_keeps_the_task_running() {
    let mut app = App::default();
    present(&mut app, &running("任务", 0), None);
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    let frame = draw(&mut app, 90, 24);
    assert!(line(&frame, app.screen.input_box.bottom() - 1).contains("再按 Ctrl+C"));
    key(&mut app, KeyCode::F(1));
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    let frame = draw(&mut app, 46, 12);
    assert!((0..12).any(|y| line(&frame, y).contains("再按 Ctrl+C")));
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
    assert_eq!(app.interrupt(now - Duration::from_secs(3)), Action::None);
    assert!(app.tick());
    assert!(app.interrupt.is_none());
}

#[test]
fn interrupt_confirmation_resets_on_edit_and_click_and_preserves_copy() {
    let mut app = App::default();
    assert_eq!(ctrl(&mut app, 'c'), Action::None);
    app.event(Event::Paste("draft".into()));
    ctrl(&mut app, 'a');
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("draft".into()));
    let _ = draw(&mut app, 100, 18);
    mouse(&mut app, DOWN, 1, 1);
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("draft".into()));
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
fn commands_keep_the_draft_and_act_on_the_panel_that_opened_the_menu() {
    let mut app = App::default();
    present(&mut app, &running("任务", 1), None);
    app.event(Event::Paste("保留草稿".into()));
    draw(&mut app, 48, 20);
    key(&mut app, KeyCode::Tab);
    draw(&mut app, 48, 20);
    command(&mut app, "/next");
    assert_eq!(app.focus, Focus::Layer(1));
    command(&mut app, "/sidebar");
    draw(&mut app, 48, 20);
    assert!(app.screen.sidebar.is_empty());
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.editor.value, "保留草稿");
    key(&mut app, KeyCode::Home);
    command(&mut app, "/select");
    assert_eq!(command(&mut app, "/copy"), Action::Copy("保留草稿".into()));
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Char('/'));
    key(&mut app, KeyCode::Char('a'));
    assert_eq!(app.editor.value, "保留草稿/a");
}

#[test]
fn clicking_the_copy_command_keeps_the_selection() {
    let mut app = App::default();
    present(&mut app, &running("示例", 0), None);
    draw(&mut app, 110, 24);
    let area = app.screen.main;
    mouse(&mut app, DOWN, area.x, area.y);
    mouse(&mut app, DRAG, area.x + 3, area.y);
    mouse(&mut app, UP, area.x + 3, area.y);
    for c in "/cop".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    draw(&mut app, 110, 24);
    let menu = app.screen.menu;
    assert_eq!(
        mouse(&mut app, DOWN, menu.x + 2, menu.y + 1),
        Action::Copy("示例".into())
    );
}

#[test]
fn popup_commands_target_the_visible_instance_and_keep_the_draft() {
    let mut app = App::default();
    present(&mut app, &running("任务", 1), None);
    app.event(Event::Paste("草稿".into()));
    app.open(Dialog::Node(2));
    key(&mut app, KeyCode::Char('/'));
    let frame = draw(&mut app, 100, 25);
    let rows: String = (0..25).map(|i| line(&frame, i)).collect();
    assert!(rows.contains("/context") && rows.contains("/cancel") && rows.contains("/close"));
    assert!(!rows.contains("/approve"));
    assert_eq!(
        command(&mut app, "cancel"),
        Action::Request(Request::Cancel(2))
    );
    command(&mut app, "/context");
    assert!(app.details);
    assert!(app.popup.is_some());
    assert_eq!(app.editor.value, "草稿");
    command(&mut app, "/close");
    assert!(app.popup.is_none());
    command(&mut app, "追加");
    assert!(app.editor.value.is_empty());
}

#[test]
fn typing_in_a_read_only_popup_resumes_the_draft_and_session_search_stays_local() {
    let mut app = App::default();
    app.event(Event::Paste("原".into()));
    key(&mut app, KeyCode::F(1));
    key(&mut app, KeyCode::Char('文'));
    assert!(app.popup.is_none());
    assert_eq!(app.editor.value, "原文");
    app.open(Dialog::Sessions(vec![]));
    key(&mut app, KeyCode::Char('搜'));
    app.event(Event::Paste("索".into()));
    assert_eq!(app.popup.as_ref().unwrap().filter, "搜索");
    assert_eq!(app.editor.value, "原文");
}

#[test]
fn session_search_accepts_slashes_and_can_close_without_a_function_key() {
    let mut app = App::default();
    app.event(Event::Paste("draft".into()));
    app.open(Dialog::Sessions(vec![]));
    for c in "folder//path".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.popup.as_ref().unwrap().filter, "folder/path");
    command(&mut app, "/close");
    assert!(app.popup.is_none());
    assert_eq!(app.editor.value, "draft");
}

#[test]
fn a_literal_slash_from_another_panel_is_inserted_into_the_original_draft() {
    let mut app = App::default();
    app.event(Event::Paste("dir".into()));
    key(&mut app, KeyCode::Tab);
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
fn resizing_a_full_screen_sidebar_keeps_the_focused_layer_visible() {
    let mut app = App::default();
    present(&mut app, &running("任务", 1), None);
    draw(&mut app, 96, 25);
    ctrl(&mut app, 'b');
    draw(&mut app, 44, 18);
    key(&mut app, KeyCode::Tab);
    draw(&mut app, 44, 18);
    assert_eq!(app.screen.sidebar.width, 44);
    draw(&mut app, 96, 25);
    assert!(!app.screen.sidebar.is_empty());
    key(&mut app, KeyCode::Down);
    command(&mut app, "/open");
    assert!(matches!(
        app.popup.as_ref().map(|p| &p.kind),
        Some(Dialog::Node(2))
    ));
}

#[test]
fn cancelling_preserves_a_draft_with_an_escaped_leading_slash() {
    let mut app = App::default();
    present(&mut app, &running("任务", 0), None);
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
    assert!(line(&frame, app.screen.menu.y).contains("当前 warn"));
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
    assert!(app.notice.as_ref().unwrap().text.contains("无效日志等级"));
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
            message: format!("日志 #{:02} · cannot load", app.logs.total),
        }));
    };
    for _ in 0..20 {
        append(&mut app);
    }
    let frame = draw(&mut app, 96, 20);
    let bar = app.screen.logs;
    assert!(line(&frame, bar.y).contains("日志 #20"));
    mouse(&mut app, DOWN, bar.x + 3, bar.y);
    draw(&mut app, 96, 20);
    let popup = app.popup.as_ref().unwrap();
    assert!(matches!(popup.kind, Dialog::Logs(_)));
    assert!(popup.transcript.pane.scroll.top > 0);
    assert!(popup.transcript.pane.doc.text().contains("module::store"));
    let area = popup.body;
    key(&mut app, KeyCode::Home);
    draw(&mut app, 96, 20);
    mouse(&mut app, DOWN, area.x, area.y + 1);
    mouse(&mut app, DRAG, area.x + 7, area.y + 1);
    mouse(&mut app, UP, area.x + 7, area.y + 1);
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("日志 #01".into()));
    app.logs.entries.pop_front();
    append(&mut app);
    let frame = draw(&mut app, 52, 16);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.y).contains("暂停  +1"));
    assert!(!popup.transcript.pane.doc.text().contains("#21"));
    assert_eq!(app.copy(), Action::Copy("日志 #01".into()));
    key(&mut app, KeyCode::End);
    draw(&mut app, 52, 16);
    let pane = &app.popup.as_ref().unwrap().transcript.pane;
    assert!(pane.scroll.follow && pane.selection.is_none());
    assert!(!pane.doc.text().contains("#01"));
    assert_eq!(pane.doc.text().matches("module::store").count(), 20);
    assert!(pane.doc.text().ends_with("#21 · cannot load"));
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
            .ends_with("#22 · cannot load")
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
    let mut tree = running("根任务", 1);
    present(&mut app, &tree, Some((2, "## 片段")));
    draw(&mut app, 100, 25);
    let layer = app.sidebar.layers[0].area;
    let main = app.main.pane.doc.text().to_owned();
    assert!(main.contains("根任务") && !main.contains("片段"));
    mouse(&mut app, DOWN, layer.x + 3, layer.y + 1);
    draw(&mut app, 100, 25);
    let popup = app.popup.as_ref().unwrap();
    assert!(matches!(popup.kind, Dialog::Node(2)));
    assert!(popup.transcript.pane.doc.text().contains("子任务"));
    assert!(
        popup.transcript.pane.doc.text().contains("◆ 片段")
            || popup.transcript.pane.doc.text().contains("▸ 片段")
    );
    present(&mut app, &tree, Some((2, "## 片段二")));
    draw(&mut app, 100, 25);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert_eq!(text.matches("片段").count(), 1);
    assert!(text.contains("片段二"));
    assert_eq!(main, app.main.pane.doc.text());
    tree.reduce(event::Event::Completed {
        node: 2,
        job: tree.node(2).unwrap().job().unwrap(),
        result: Message::new(Role::Assistant, vec![Content::new_text("## 最终回答")]),
        plan: None,
    });
    present(&mut app, &tree, None);
    draw(&mut app, 100, 25);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(text.contains("最终回答") && !text.contains("片段"));
    key(&mut app, KeyCode::Esc);
    assert!(app.popup.is_none());
}

#[test]
fn user_text_has_a_full_width_background_without_role_labels() {
    let mut app = App::default();
    let input = format!("{}\n\n最后一行", "中文段落".repeat(10));
    let tree = running(&input, 0);
    present(&mut app, &tree, Some((1, "普通回答")));
    let frame = draw(&mut app, 46, 20);
    let area = app.screen.main;
    let doc = &app.main.pane.doc;
    assert!(doc.text().starts_with(&input));
    assert!(!doc.text().contains("Windai"));
    assert!(!doc.text().contains("● 你"));
    let last = doc.position(doc.text().find("最后一行").unwrap()).0 as u16;
    let answer = doc.position(doc.text().find("普通回答").unwrap()).0 as u16;
    assert!(last >= 3);
    let bg = frame[(area.x, area.y)].bg;
    assert_ne!(bg, BG);
    for y in area.y..=area.y + last {
        assert_eq!(frame[(area.x - 1, y)].symbol(), "▎");
        assert_eq!(frame[(area.x, y)].bg, bg);
        assert_eq!(frame[(area.right() - 2, y)].bg, bg);
    }
    assert_eq!(frame[(area.x, area.y + answer)].bg, BG);
    assert_eq!(frame[(area.x - 1, area.y + answer)].symbol(), " ");
    let frame = draw(&mut app, 46, 20);
    assert_eq!(frame[(area.x, area.y + last)].bg, bg);
}

#[test]
fn abort_displays_one_status_instead_of_repeating_the_agent_marker() {
    let mut app = App::default();
    let mut tree = running("任务", 0);
    tree.reduce(event::Event::Abort { node: 1 });
    present(&mut app, &tree, None);
    draw(&mut app, 80, 18);
    let text = app.main.pane.doc.text();
    assert!(text.contains("已中止") && !text.contains("aborted"));
}

fn tool_results() -> Tree {
    let mut tree = running("列出文件", 0);
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: Message::new(
            Role::Assistant,
            vec![
                Content::new_text("## 查询中"),
                Content::new_tool_req("a", "list_files", Some("{}")),
                Content::new_tool_req("b", "read_file", Some("{}")),
            ],
        ),
        plan: Some(Plan {
            steps: vec![
                Step::Deny {
                    call_id: "a".into(),
                    reason: "文件清单\n".repeat(500),
                },
                Step::Deny {
                    call_id: "b".into(),
                    reason: "文件内容".into(),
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
    assert!(!text.contains("文件清单") && !text.contains("文件内容"));
    assert!(app.main.pane.doc.len() < 20);
    let y = (area.y..area.bottom())
        .find(|&y| {
            let row = line(&frame, y);
            row.contains('▸') && row.contains("list_files")
        })
        .unwrap();
    MARKDOWN_PARSES.set(0);
    ROW_RENDERS.set(0);
    mouse(&mut app, DOWN, area.x + 2, y);
    mouse(&mut app, UP, area.x + 2, y);
    let frame = draw(&mut app, 110, 30);
    assert!(line(&frame, y).contains('▾'));
    assert_eq!(ROW_RENDERS.get(), usize::from(area.bottom() - y));
    assert!(app.main.pane.doc.text().contains("文件清单"));
    assert!(!app.main.pane.doc.text().contains("文件内容"));
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    present(&mut app, &tree, Some((1, "正在汇总")));
    draw(&mut app, 110, 30);
    assert!(app.main.pane.doc.text().contains("文件清单"));
    mouse(&mut app, DOWN, area.x + 2, y);
    mouse(&mut app, UP, area.x + 2, y);
    draw(&mut app, 110, 30);
    assert!(!app.main.pane.doc.text().contains("文件清单"));
    assert!(app.main.pane.doc.text().contains("正在汇总"));
    assert!(app.main.pane.scroll.follow);
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    app.open(Dialog::Node(1));
    draw(&mut app, 110, 30);
    let text = app.popup.as_ref().unwrap().transcript.pane.doc.text();
    assert!(text.contains("文件清单") && text.contains("文件内容"));
}

#[test]
fn repeated_tool_calls_have_distinct_headers_even_on_narrow_screens() {
    let mut app = App::default();
    let mut tree = running("列表", 0);
    let name = "很长的工具名称".repeat(10);
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: Message::new(
            Role::Assistant,
            vec![
                Content::new_tool_req("one", &name, None::<String>),
                Content::new_tool_req("two", &name, None::<String>),
            ],
        ),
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
    assert_ne!(rows[0], rows[1]);
    assert!(rows.iter().all(|row| row.contains("展开")));
    command(&mut app, "/tools");
    let frame = draw(&mut app, 22, 14);
    let y = app.popup.as_ref().unwrap().body.y;
    assert!(line(&frame, y).contains("#2"));
    assert!(line(&frame, y + 1).contains("#1"));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    draw(&mut app, 22, 14);
    assert!(app.main.pane.doc.text().contains("first result"));
    assert!(!app.main.pane.doc.text().contains("second result"));
}

#[test]
fn tool_picker_opens_the_chosen_result_and_preserves_it_on_reflow() {
    let mut app = App::default();
    let tree = tool_results();
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    command(&mut app, "/tools");
    let frame = draw(&mut app, 100, 24);
    let body = app.popup.as_ref().unwrap().body;
    assert!(line(&frame, body.y).contains("read_file"));
    key(&mut app, KeyCode::Enter);
    assert!(app.popup.is_none());
    draw(&mut app, 100, 24);
    key(&mut app, KeyCode::F(3));
    draw(&mut app, 44, 18);
    let text = app.main.pane.doc.text();
    assert!(text.contains("文件内容") && !text.contains("文件清单"));
}

#[test]
fn tool_replacement_keeps_following_results_and_live_content_aligned() {
    let mut app = App::default();
    let tree = tool_results();
    present(&mut app, &tree, Some((1, "## 实时")));
    draw(&mut app, 100, 24);
    let tools = app.main.tool_items();
    for (which, first, second) in [
        (1, true, false),
        (0, true, true),
        (1, false, true),
        (0, false, false),
    ] {
        app.main.toggle_tool_id(&tools[which].id);
        let tail = format!("## 实时 {which} {first} {second}");
        present(&mut app, &tree, Some((1, &tail)));
        key(&mut app, KeyCode::End);
        draw(&mut app, 100, 24);
        let doc = &app.main.pane.doc;
        assert_eq!(doc.text().contains("文件清单"), first);
        assert_eq!(doc.text().contains("文件内容"), second);
        assert_eq!(doc.text().matches("实时").count(), 1);
        assert!(doc.text().ends_with(&tail[3..]));
        let at = doc.text().find("实时").unwrap();
        let (row, col) = doc.position(at);
        assert_eq!(doc.hit(row, col).start, at);
    }
    app.main.toggle_tool_id(&tools[0].id);
    app.update(Update::Current(Current {
        id: "different".into(),
        ..Current::default()
    }));
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    assert!(!app.main.pane.doc.text().contains("文件内容"));
}

#[test]
fn wheel_only_paints_newly_exposed_rows() {
    let mut app = App::default();
    let tree = running("任务", 0);
    let markdown = (0..80)
        .map(|i| format!("**编号** {i}\n\n"))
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
fn stream_update_only_formats_the_changed_block() {
    let mut app = App::default();
    let tree = running("任务", 0);
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    assert!(app.main.pane.doc.text().contains("正在请求"));
    present(&mut app, &tree, Some((1, "## 保留标题")));
    let mut view = app.current.view.clone();
    for text in ["初稿", "定稿"] {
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
    assert!(!text.contains("正在请求"));
    assert!(text.contains("保留标题") && text.contains("定稿") && !text.contains("初稿"));
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    MARKDOWN_PARSES.set(0);
    ROW_RENDERS.set(0);
    let blocks = &mut view.live.get_mut(&1).unwrap().blocks;
    Arc::make_mut(blocks.get_mut(&0).unwrap()).append_text("二");
    app.update(Update::Current(Current {
        id: "demo".into(),
        view,
        ..Current::default()
    }));
    draw(&mut app, 100, 24);
    let text = app.main.pane.doc.text();
    assert!(text.contains("保留标题二") && text.ends_with("定稿"));
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    assert_eq!(ROW_RENDERS.get(), 1);
}

#[test]
fn live_markdown_reuses_unchanged_lines_and_detects_style_changes() {
    let mut app = App::default();
    let tree = running("任务", 0);
    let prefix = "中文 **跨行** example ".repeat(30);
    present(&mut app, &tree, Some((1, &format!("{prefix}\n\n正在写"))));
    draw(&mut app, 100, 24);
    ROW_RENDERS.set(0);
    present(&mut app, &tree, Some((1, &format!("{prefix}\n\n正在写入"))));
    draw(&mut app, 100, 24);
    assert!(app.main.pane.doc.text().ends_with("正在写入"));
    assert_eq!(ROW_RENDERS.get(), 1);
    present(
        &mut app,
        &tree,
        Some((1, &format!("{prefix}\n\n**正在写入**"))),
    );
    let frame = draw(&mut app, 100, 24);
    let pane = &app.main.pane;
    let (row, _) = pane.doc.position(pane.doc.text().find("正在写入").unwrap());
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
    let mut tree = Tree::new(broadcast::channel(64).0);
    tree.reduce(event::Event::AppendPrompt {
        node: None,
        prompt: Message::new(Role::System, vec![Content::new_text("系统指令")]),
    });
    tree.reduce(event::Event::Enqueue {
        node: None,
        input: Message::new(Role::User, vec![Content::new_text("任务")]),
    });
    present(&mut app, &tree, Some((1, "## 正文")));
    draw(&mut app, 100, 24);
    MARKDOWN_PARSES.set(0);
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: Message::new(Role::Assistant, vec![Content::new_text("## 正文")]),
        plan: None,
    });
    present(&mut app, &tree, None);
    draw(&mut app, 100, 24);
    assert!(!app.main.pane.doc.text().contains("正在生成"));
    assert!(!app.main.pane.doc.text().contains("系统指令"));
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    let start = app.main.pane.doc.text().find("正文").unwrap();
    app.main.pane.selection = Some(start..start + "正文".len());
    key(&mut app, KeyCode::F(3));
    draw(&mut app, 100, 24);
    assert!(app.main.pane.doc.text().contains("系统指令"));
    assert_eq!(app.main.pane.selected(), Some("正文"));
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    draw(&mut app, 60, 24);
    assert_eq!(MARKDOWN_PARSES.get(), 1);
}

#[test]
fn reading_history_defers_offscreen_deltas_until_the_live_block_is_visible() {
    let mut app = App::default();
    let tree = running(&"历史内容\n".repeat(80), 0);
    present(&mut app, &tree, Some((1, "开头")));
    draw(&mut app, 100, 24);
    key(&mut app, KeyCode::Home);
    draw(&mut app, 100, 24);
    MARKDOWN_PARSES.set(0);
    for text in ["开头 **追加", "开头 **追加**"] {
        present(&mut app, &tree, Some((1, text)));
        draw(&mut app, 100, 24);
    }
    assert_eq!(MARKDOWN_PARSES.get(), 0);
    assert_eq!(app.main.pane.scroll.top, 0);
    key(&mut app, KeyCode::End);
    let frame = draw(&mut app, 100, 24);
    assert_eq!(MARKDOWN_PARSES.get(), 1);
    assert!(line(&frame, app.screen.main.bottom() - 1).contains("开头 追加"));
}

#[test]
fn local_scrollbars_and_splitter_do_not_scroll_the_root() {
    let mut app = App::default();
    let tree = running(&"内容\n".repeat(100), 35);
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
    let tree = running("中文 example 测试\n第二行", 0);
    present(&mut app, &tree, None);
    draw(&mut app, 100, 22);
    let a = app.screen.main;
    let y = a.y;
    mouse(&mut app, DOWN, a.x + 1, y);
    mouse(&mut app, DRAG, a.x + 3, y);
    mouse(&mut app, UP, a.x + 3, y);
    let buffer = draw(&mut app, 100, 22);
    assert_eq!(buffer[(a.x, y)].bg, SELECTED.bg.unwrap());
    assert_eq!(buffer[(a.x + 3, y)].bg, SELECTED.bg.unwrap());
    assert_ne!(buffer[(a.x + 4, y)].bg, SELECTED.bg.unwrap());
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("中文".into()));
    mouse(&mut app, DOWN, a.x + 2, y + 1);
    mouse(&mut app, DRAG, a.x + 5, y);
    mouse(&mut app, UP, a.x + 5, y);
    assert_eq!(
        ctrl(&mut app, 'c'),
        Action::Copy("example 测试\n第二".into())
    );
    for _ in 0..2 {
        mouse(&mut app, DOWN, a.x + 7, y);
        mouse(&mut app, UP, a.x + 7, y);
    }
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("example".into()));
    mouse(&mut app, DOWN, a.x + 7, y);
    mouse(&mut app, UP, a.x + 7, y);
    assert_eq!(
        ctrl(&mut app, 'c'),
        Action::Copy("中文 example 测试".into())
    );
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.focus, Focus::Input);
    assert!(app.main.pane.selected().is_none());
}

#[test]
fn selection_can_extend_beyond_the_viewport_and_reading_pauses_follow() {
    let mut app = App::default();
    let tree = running("开头", 0);
    let long = (0..50).map(|i| format!("第{i}行\n\n")).collect::<String>();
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
    assert!(text.starts_with("开头"));
    assert!(text.lines().count() > area.height.into());
    let top = app.main.pane.scroll.top;
    present(&mut app, &tree, Some((1, &format!("{long}追加"))));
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
        fs::write(dir.join("mod.json"), json!({"name":name,"version":2,"default_enabled":true,"description":format!("Description {i}")}).to_string()).unwrap();
        fs::write(dir.join("prompts").join(format!("{i}.md")), "body").unwrap();
    }
    let mut allocator = Allocator::open(dirs, Default::default()).unwrap();
    let topic = allocator.create_topic("work", tmp.path()).await.unwrap();
    let mut app = App::default();
    app.update(Update::Resources(
        Catalog {
            snapshot: topic.snapshot().await.unwrap(),
            installed: Vec::new(),
        },
        None,
    ));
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
            .contains("暂无")
    );
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.sidebar.layers[1].list.scroll.top, 3);
    allocator.shutdown().await;
}

#[test]
fn management_and_mod_tabs_toggle_the_right_resource_and_show_feedback_in_place() {
    let id = |source: &str| ModelId {
        source: source.into(),
        name: "chat".into(),
    };
    let catalog = |first: bool, second: bool| {
        let mut catalog = Catalog {
            installed: vec!["one".into(), "two".into()],
            ..Catalog::default()
        };
        for source in ["one", "two"] {
            if source == "one" && !first {
                continue;
            }
            catalog.snapshot.enabled_mods.insert(source.into());
            catalog.snapshot.models.push(ModelInfo {
                unavailable_reason: None,
                id: id(source),
                description: format!("Description {source}"),
                context_window: None,
                is_llm: true,
                enabled: source == "one" || second,
                available: source != "two",
            });
        }
        catalog
    };
    let mut app = App::default();
    app.update(Update::Resources(catalog(true, true), None));
    key(&mut app, KeyCode::F(2));
    draw(&mut app, 98, 24);
    assert_eq!(key(&mut app, KeyCode::Char(' ')), Action::None);
    assert!(app.management.is_some());
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    key(&mut app, KeyCode::Left);
    let action = key(&mut app, KeyCode::Enter);
    assert_eq!(
        action,
        Action::Request(Request::SetEnabled(Resource::Mod("one".into()), false))
    );
    assert!(app.notice.is_none());
    app.update(Update::Resources(
        catalog(false, true),
        Some(Resource::Mod("one".into())),
    ));
    let frame = draw(&mut app, 98, 24);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.bottom() - 2).contains("已停用 Mod one"));
    let area = popup.body;
    assert_eq!(
        mouse(&mut app, DOWN, area.x + 2, area.y),
        Action::Request(Request::SetEnabled(Resource::Mod("one".into()), true))
    );
    app.update(Update::Resources(
        catalog(true, true),
        Some(Resource::Mod("one".into())),
    ));
    let frame = draw(&mut app, 98, 24);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.bottom() - 2).contains("已启用 Mod one"));
    let tab = popup.tabs[1];
    mouse(&mut app, DOWN, tab.x + 1, tab.y);
    let frame = draw(&mut app, 98, 24);
    let area = app.popup.as_ref().unwrap().body;
    assert!(line(&frame, area.y).contains("one/chat"));
    assert!(line(&frame, area.y + 1).contains("配置不可用"));
    key(&mut app, KeyCode::Down);
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Request(Request::SetEnabled(Resource::Model(id("two")), false))
    );
    app.update(Update::Resources(
        catalog(true, false),
        Some(Resource::Model(id("two"))),
    ));
    let frame = draw(&mut app, 98, 24);
    let popup = app.popup.as_ref().unwrap();
    assert!(line(&frame, popup.area.bottom() - 2).contains("已取消勾选 模型 two/chat"));
    assert!(line(&frame, popup.body.bottom() + 2).contains("Description two"));
    key(&mut app, KeyCode::Esc);
    app.open(Dialog::Module("two".into()));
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
        Some(Resource::Model(id("two"))),
    ));
    let frame = draw(&mut app, 98, 24);
    let bottom = app.popup.as_ref().unwrap().area.bottom() - 2;
    assert!(line(&frame, bottom).contains("已勾选 模型 two/chat · 配置不可用"));
    app.update(Update::Notice("更新失败".into()));
    let frame = draw(&mut app, 98, 24);
    assert!(line(&frame, bottom).contains("更新失败"));
    assert_eq!(app.notice.as_ref().unwrap().color, RED);
}

#[test]
fn small_terminal_and_resize_keep_the_sidebar_accessible() {
    let mut app = App::default();
    let tree = running("中文内容", 2);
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
    assert_eq!(frame[(1, 0)].bg, MINT);
    assert!(app.screen.sidebar.is_empty());
    key(&mut app, KeyCode::Tab);
    draw(&mut app, 52, 15);
    assert!(!app.screen.sidebar.is_empty());
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    draw(&mut app, 52, 15);
    assert!(matches!(app.popup.unwrap().kind, Dialog::Node(2)));
}

#[test]
fn live_selection_stays_on_the_same_text_through_completion_and_reflow() {
    let mut app = App::default();
    let mut tree = running("任务", 0);
    present(&mut app, &tree, Some((1, "延迟 **输出**")));
    draw(&mut app, 110, 24);
    let doc = &app.main.pane.doc;
    let start = doc.text().find("输出").unwrap();
    let (row, col) = doc.position(start);
    let x = app.screen.main.x + col as u16;
    let y = app.screen.main.y + row as u16;
    mouse(&mut app, DOWN, x, y);
    mouse(&mut app, DRAG, x + 3, y);
    mouse(&mut app, UP, x + 3, y);
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("输出".into()));
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: Message::new(
            Role::Assistant,
            vec![Content::new_text("延迟 **输出** 完成")],
        ),
        plan: None,
    });
    present(&mut app, &tree, None);
    draw(&mut app, 110, 24);
    assert_eq!(app.copy(), Action::Copy("输出".into()));
    draw(&mut app, 54, 20);
    assert_eq!(app.copy(), Action::Copy("输出".into()));
}

#[test]
fn denying_a_fork_can_remove_the_entire_inherited_prefix_while_the_popup_is_open() {
    use agent::tools::CallOptions;
    let mut app = App::default();
    let mut tree = running("继承任务", 0);
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 1,
        result: Message::new(Role::Assistant, vec![Content::new_text("继承结果")]),
        plan: None,
    });
    tree.reduce(event::Event::Enqueue {
        node: None,
        input: Message::new(Role::User, vec![Content::new_text("任务")]),
    });
    tree.reduce(event::Event::Completed {
        node: 1,
        job: 2,
        result: Message::new(
            Role::Assistant,
            vec![Content::new_tool_req("call", "model", Some("{}"))],
        ),
        plan: Some(Plan {
            steps: vec![Step::Spawn(Spawn {
                tool: "model".into(),
                options: CallOptions {
                    fork: true,
                    approval: true,
                    ..Default::default()
                },
                target: SpawnTarget::Model {
                    call_id: Some("call".into()),
                    input: vec![Content::new_text("审批任务")],
                },
            })],
        }),
    });
    present(&mut app, &tree, None);
    assert!(app.approvals.visible());
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(key(&mut app, KeyCode::Char('y')), Action::None);
    assert_eq!(key(&mut app, KeyCode::Char('n')), Action::None);
    assert_eq!(key(&mut app, KeyCode::Esc), Action::None);
    present(&mut app, &tree, None);
    assert!(!app.approvals.visible());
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
            .contains("继承结果")
    );
    command(&mut app, "/approvals");
    assert!(app.approvals.visible());
    assert_eq!(key(&mut app, KeyCode::Right), Action::None);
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
    assert!(!text.contains("继承结果"));
    assert!(text.contains("rejected"));
}

#[test]
fn multiline_input_scrolls_and_can_be_edited_after_dragging_the_thumb() {
    let mut app = App::default();
    let original = (0..20)
        .map(|i| format!("第{i}行"))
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
    mouse(&mut app, UP, input.x + 4, input.y);
    assert_eq!(ctrl(&mut app, 'c'), Action::Copy("第0行".into()));
    key(&mut app, KeyCode::Char('A'));
    assert_eq!(app.editor.value, original.replacen("第0行", "A", 1));
}
