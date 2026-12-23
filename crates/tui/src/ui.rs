mod activity;
mod approval;
mod arguments;
mod command;
mod dialog;
mod draw;
mod input;
mod keys;
mod layout;
mod logs;
mod manage;
mod mouse;
mod scroll;
mod sidebar;
mod text;
mod theme;
mod transcript;
mod usage;
mod widgets;

use crate::backend::{Catalog, Current, Refresh, Request, Resource, Update};
use crate::logging::History;
use activity::Activity;
use agent::tools::{SEPARATOR, ToolId};
use approval::Approvals;
use command::Command;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use dialog::{Dialog, Popup};
use input::Editor;
use layout::Screen;
use manage::Management;
use mouse::Mouse;
use ratatui::style::Color;
use serde_json::{Map, Value};
use sidebar::{Sidebar, Target};
use std::mem;
use std::sync::Arc;
use std::time::{Duration, Instant};
use strum::{AsRefStr, EnumString, VariantArray};
use theme::{GOLD, MINT, RED};
use tools::{tool, tool_router};
use tracing::level_filters::LevelFilter;
use transcript::{Reasoning, Transcript};

pub struct TuiTools;

#[tool_router(host, source = "tui")]
impl TuiTools {
    #[tool(description = "Show Windai terminal commands, shortcuts and setup help.")]
    pub fn help(&self) -> String {
        dialog::help_text()
    }
}

const REASONS: &[Reason] = Reason::VARIANTS;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, AsRefStr, EnumString, VariantArray)]
#[strum(serialize_all = "lowercase")]
pub enum Reason {
    None,
    Low,
    #[default]
    Medium,
    High,
    XHigh,
    Max,
}

impl Reason {
    const KEY: &'static str = "reason";

    pub fn selected(config: &Map<String, Value>) -> Option<Self> {
        config.get(Self::KEY)?.as_str()?.parse().ok()
    }

    pub fn next(self) -> Self {
        REASONS[(self as usize + 1) % REASONS.len()]
    }

    pub fn config(self) -> Map<String, Value> {
        Map::from_iter([(Self::KEY.into(), self.label().into())])
    }

    pub fn label(&self) -> &str {
        self.as_ref()
    }

    fn color(self) -> Color {
        theme::REASON_COLORS[self as usize]
    }
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Request(Request),
    Copy(String),
    LogLevel(LevelFilter),
    Quit,
    None,
}

#[derive(Default)]
pub struct App {
    pub logs: History,
    current: Current,
    approvals: Approvals,
    management: Option<Management>,
    catalog: Catalog,
    editor: Editor,
    draft: Option<Editor>,
    main: Transcript,
    reasoning: Reasoning,
    activity: Option<Activity>,
    usage: Option<usage::Totals>,
    sidebar: Sidebar,
    popup: Option<Popup>,
    screen: Screen,
    mouse: Mouse,
    details: bool,
    notice: Option<Notice>,
    interrupt: Option<Instant>,
}

struct Notice {
    text: String,
    color: Color,
    until: Instant,
}

fn model_name(source: &str, name: &str) -> String {
    format!("{source}/{name}")
}

fn tool_name(name: &str) -> String {
    ToolId::from_full_name(name).map_or_else(
        || name.rsplit(SEPARATOR).next().unwrap_or(name).to_owned(),
        |id| id.tool_name,
    )
}

pub fn is_interrupt(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

impl App {
    fn notice(&mut self, text: &str) {
        self.feedback(text, GOLD);
    }

    pub fn error(&mut self, text: String) {
        self.feedback(text, RED);
    }

    fn feedback(&mut self, text: impl Into<String>, color: Color) {
        self.notice = Some(Notice {
            text: text.into(),
            color,
            until: Instant::now() + Duration::from_secs(4),
        });
    }

    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let expired = self.notice.take_if(|n| n.until <= now).is_some();
        self.auto_scroll() || expired || !self.screen.activity.is_empty()
    }

    fn clear_active_input(&mut self) -> bool {
        if let Some(popup) = &mut self.popup
            && matches!(popup.kind, Dialog::Sessions(_))
            && self.draft.is_none()
        {
            if popup.filter.value.is_empty() {
                return false;
            }
            popup.filter = Editor::default();
            popup.list = Default::default();
        } else if !self.editor.value.is_empty() {
            self.editor = self.draft.take().unwrap_or_default();
        } else {
            return false;
        }
        self.mouse = Mouse::default();
        true
    }

    fn interrupt(&mut self, now: Instant) -> Action {
        let previous = self.interrupt.take();
        let modal = self.approvals.visible() || self.management.is_some();
        if !modal && self.clear_active_input() {
            return Action::None;
        }
        if previous.is_some_and(|until| until > now) {
            return Action::Quit;
        }
        self.interrupt = Some(now + Duration::from_secs(2));
        if modal { Action::None } else { self.copy() }
    }

    pub fn update(&mut self, update: Update) {
        match update {
            Update::Current(current) => {
                if self.approvals.sync(&current.approvals) {
                    self.mouse = Mouse::default();
                }
                let switched = self.current.id != current.id;
                if switched {
                    self.restore_draft();
                    self.main = Transcript::default();
                    self.popup = None;
                    self.mouse = Mouse::default();
                }
                let changed =
                    switched || !Arc::ptr_eq(&current.view.nodes, &self.current.view.nodes);
                if changed {
                    self.sidebar.tree(&current.view, switched);
                    let root = current.view.root();
                    self.activity = root.and_then(Activity::of);
                    self.usage = root.and_then(usage::Totals::of);
                }
                self.current = current;
                self.main.dirty = true;
                if let Some(popup) = &mut self.popup
                    && (matches!(popup.kind, Dialog::Node(_))
                        || (changed && matches!(popup.kind, Dialog::Usage)))
                {
                    popup.transcript.dirty = true;
                }
            }
            Update::Edited(result) => self.edit_result(result),
            Update::Resources(catalog, change) => {
                let lost = self.catalog.usable_llms() > 0 && catalog.usable_llms() == 0;
                if self
                    .management
                    .as_ref()
                    .is_some_and(|panel| panel.already_disabled(&catalog))
                {
                    self.management = None;
                }
                let scan_errors = !catalog.snapshot.diagnostics.is_empty()
                    && (change == Refresh::Reload
                        || catalog.snapshot.diagnostics != self.catalog.snapshot.diagnostics);
                self.sidebar.modules(&catalog);
                if let Some(popup) = &mut self.popup {
                    popup.refresh_models(&self.catalog, &catalog);
                    popup.transcript.dirty = true;
                }
                self.catalog = catalog;
                if lost {
                    self.notice("No chat models");
                } else if scan_errors {
                    self.notice("Failed to load Mods");
                } else {
                    match change {
                        Refresh::Sync => (),
                        Refresh::Reload => self.feedback("Reloaded", MINT),
                        Refresh::Selection(Resource::Model(id))
                            if self
                                .catalog
                                .snapshot
                                .models
                                .iter()
                                .any(|m| m.id == id && m.enabled && !m.available) =>
                        {
                            self.notice("Invalid config");
                        }
                        Refresh::Selection(_) => self.feedback("Updated", MINT),
                    }
                }
            }
            Update::Sessions(items) => self.open(Dialog::Sessions(items)),
            Update::Notice(message) => {
                self.approvals.retry();
                self.error(message);
            }
        }
    }

    fn open(&mut self, kind: Dialog) {
        self.restore_draft();
        self.mouse = Mouse::default();
        if matches!(kind, Dialog::Manage | Dialog::Module(_) | Dialog::Models) {
            self.notice = None;
        }
        self.popup = Some(Popup::new(kind));
    }

    pub fn logs_visible(&self) -> bool {
        matches!(self.popup.as_ref().map(|p| &p.kind), Some(Dialog::Logs(_)))
    }

    fn activate(&mut self, i: usize) {
        match self.sidebar.layers[i].target() {
            Some(Target::Node(id)) => self.open(Dialog::Node(id)),
            Some(Target::Module(name)) => self.open(Dialog::Module(name)),
            None => (),
        }
    }

    fn popup_action(&mut self) -> Action {
        let Some(request) = self.popup.as_ref().and_then(|p| p.action(&self.catalog)) else {
            return Action::None;
        };
        if let Request::SetEnabled(item, false) = &request
            && self.catalog.removes_last_llm(item)
        {
            self.management = Some(Management::disable(item.clone()));
            return Action::None;
        }
        if matches!(request, Request::Resume(_)) {
            self.popup = None;
        }
        Action::Request(request)
    }

    fn submit(&mut self) -> Action {
        if self.editor.value.trim().is_empty() {
            return Action::None;
        }
        if let Some(command) = self.editor.chosen() {
            if !matches!(command, Command::LogLevel | Command::Efforts) {
                self.editor = Editor::default();
                self.restore_draft();
            }
            return self.execute(command);
        }
        if let Some((command, _)) = self.editor.argument() {
            self.notice(if command == Command::Efforts {
                "Invalid effort"
            } else {
                "Invalid log level"
            });
            return Action::None;
        }
        let value = mem::take(&mut self.editor).value;
        self.restore_draft();
        self.main.pane.scroll.follow = true;
        self.main.pane.selection = None;
        Action::Request(Request::Send(if value.starts_with("//") {
            value[1..].to_owned()
        } else {
            value
        }))
    }

    pub fn event(&mut self, event: Event) -> Action {
        if self.approvals.visible() && !matches!(&event, Event::Key(key) if is_interrupt(*key)) {
            self.interrupt = None;
            return self.approvals.event(event, &self.current.approvals);
        }
        if self.management.is_some() && !matches!(&event, Event::Key(key) if is_interrupt(*key)) {
            self.interrupt = None;
            return self.edit_event(event);
        }
        match event {
            Event::Key(key) if is_interrupt(key) => {
                if key.kind == KeyEventKind::Press {
                    self.interrupt(Instant::now())
                } else {
                    Action::None
                }
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.interrupt = None;
                self.key(key)
            }
            Event::Mouse(event) => {
                if matches!(event.kind, MouseEventKind::Down(_)) {
                    self.interrupt = None;
                }
                self.mouse(event)
            }
            Event::Paste(text) => {
                self.interrupt = None;
                self.paste(&text);
                Action::None
            }
            Event::Resize(_, _) => {
                self.mouse = Mouse::default();
                Action::None
            }
            _ => Action::None,
        }
    }
}

#[cfg(test)]
mod tests;
