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

use crate::backend::{Catalog, Current, Request, Resource, Update};
use crate::logging::History;
use approval::Approvals;
use command::Command;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use dialog::{Dialog, Popup};
use input::Editor;
use layout::Screen;
use manage::Management;
use mouse::Mouse;
use ratatui::style::Color;
use sidebar::{Sidebar, Target};
use std::mem;
use std::sync::Arc;
use std::time::{Duration, Instant};
use theme::{GOLD, MINT, RED};
use tracing::level_filters::LevelFilter;
use transcript::{Reasoning, Transcript};
use usage::UsageSummary;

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
    usage: UsageSummary,
    editor: Editor,
    draft: Option<Editor>,
    main: Transcript,
    reasoning: Reasoning,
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

pub fn is_interrupt(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

impl App {
    pub fn notice(&mut self, text: impl Into<String>) {
        self.feedback(text.into(), GOLD);
    }

    fn feedback(&mut self, text: String, color: Color) {
        self.notice = Some(Notice {
            text,
            color,
            until: Instant::now() + Duration::from_secs(4),
        });
    }

    fn selection_notice(&mut self, item: Resource) {
        let selected = self.catalog.selected(&item);
        let action = match (&item, selected) {
            (Resource::Mod(_), true) => "已启用",
            (Resource::Mod(_), false) => "已停用",
            (Resource::Model(_), true) => "已勾选",
            (Resource::Model(_), false) => "已取消勾选",
        };
        let unavailable = matches!(&item, Resource::Model(id) if selected && self.catalog.snapshot.models.iter().any(|m| &m.id == id && !m.available));
        let detail = if unavailable {
            "配置不可用".into()
        } else if !selected && self.catalog.usable_llms() == 0 {
            "无可用语言模型，可通过 /mods 恢复".into()
        } else {
            format!("{} 个可用模型", self.catalog.usable_models())
        };
        self.feedback(
            format!("{action} {} · {detail}", item.label()),
            if selected && !unavailable { MINT } else { GOLD },
        );
    }

    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let expired = self.notice.take_if(|n| n.until <= now).is_some();
        self.auto_scroll() || expired
    }

    fn interrupt(&mut self, now: Instant) -> Action {
        if self.interrupt.take().is_some_and(|until| until > now) {
            return Action::Quit;
        }
        self.interrupt = Some(now + Duration::from_secs(2));
        self.copy()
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
                }
                self.current = current;
                if changed {
                    self.refresh_usage();
                }
                self.main.dirty = true;
                if let Some(popup) = &mut self.popup
                    && matches!(popup.kind, Dialog::Node(_))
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
                    && catalog.snapshot.diagnostics != self.catalog.snapshot.diagnostics;
                self.sidebar.modules(&catalog);
                self.catalog = catalog;
                self.refresh_usage();
                if let Some(popup) = &mut self.popup {
                    popup.transcript.dirty = true;
                }
                if let Some(item) = change {
                    self.selection_notice(item);
                } else if lost {
                    self.notice("资源已变更 · 无可用语言模型，可通过 /mods 恢复");
                } else if scan_errors {
                    self.notice(format!(
                        "{} 项 Mod 加载失败 · F2 后按 D 查看诊断",
                        self.catalog.snapshot.diagnostics.len()
                    ));
                } else if !self.current.id.is_empty() && self.notice.is_none() {
                    self.notice(format!(
                        "已重载 · {} 个 Mod，已启用 {} 个",
                        self.catalog.installed.len(),
                        self.catalog.snapshot.mods.len()
                    ));
                }
            }
            Update::Sessions(items) => self.open(Dialog::Sessions(items)),
            Update::Notice(message) => {
                self.approvals.retry();
                self.feedback(message, RED);
            }
        }
    }

    fn refresh_usage(&mut self) {
        let usage = UsageSummary::new(&self.current.view, &self.catalog);
        if self.usage != usage {
            self.usage = usage;
            if let Some(popup) = &mut self.popup
                && matches!(popup.kind, Dialog::Usage)
            {
                popup.transcript.dirty = true;
            }
        }
    }

    fn open(&mut self, kind: Dialog) {
        self.restore_draft();
        self.mouse = Mouse::default();
        if matches!(kind, Dialog::Manage | Dialog::Module(_)) {
            self.notice = None;
        }
        self.popup = Some(Popup::new(kind));
    }

    fn open_logs(&mut self) {
        self.open(Dialog::Logs(Default::default()));
    }

    fn activate(&mut self, i: usize) {
        match self.sidebar.layers[i].target() {
            Some(Target::Node(id)) => self.open(Dialog::Node(id)),
            Some(Target::Module(name)) => self.open(Dialog::Module(name)),
            None => (),
        }
    }

    fn popup_action(&mut self) -> Action {
        if let Some(popup) = &self.popup
            && let Dialog::Tools(items) = &popup.kind
            && let Some(tool) = items.get(popup.list.selected)
        {
            self.main.toggle_tool_id(&tool.id);
            self.popup = None;
            return Action::None;
        }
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
        let command = self.editor.chosen();
        if command.is_none()
            && self.editor.value.starts_with('/')
            && !self.editor.value.starts_with("//")
        {
            if self.editor.level_argument().is_some() {
                self.notice("无效日志等级 · info / warn / error / debug / trace / off");
            } else {
                self.notice("未知指令 · 按 / 查看列表，输入 // 可发送以 / 开头的文本");
            }
            return Action::None;
        }
        if let Some(command) = command {
            if command != Command::LogLevel {
                self.editor = Editor::default();
                self.restore_draft();
            }
            return self.execute(command);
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
