use super::dialog::{Dialog, Popup};
use super::mouse::Mouse;
use super::{Action, App, Reason};
use crate::backend::Request;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::borrow::Cow;
use std::mem;
use strum::AsRefStr;
use tracing::level_filters::LevelFilter;

#[derive(AsRefStr, Clone, Copy, Debug, PartialEq, Eq)]
#[strum(serialize_all = "lowercase", prefix = "/")]
pub enum Command {
    Help,
    Login,
    Mods,
    Models,
    Efforts,
    SetReason(Reason),
    Context,
    Logs,
    Usage,
    Sidebar,
    New,
    Resume,
    Reload,
    LogLevel,
    SetLevel(LevelFilter),
    Cancel,
    Close,
    Quit,
}

impl Command {
    pub const MAIN: &'static [Self] = &[
        Self::Help,
        Self::Login,
        Self::Mods,
        Self::Models,
        Self::Efforts,
        Self::Context,
        Self::Logs,
        Self::Sidebar,
        Self::New,
        Self::Resume,
        Self::Cancel,
        Self::Quit,
        Self::Reload,
        Self::LogLevel,
        Self::Usage,
    ];

    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Self::SetReason(reason) => {
                format!("{} {}", Self::Efforts.as_ref(), reason.label()).into()
            }
            Self::SetLevel(level) => format!("{} {level}", Self::LogLevel.as_ref()).into(),
            _ => self.as_ref().into(),
        }
    }

    pub fn description(self, popup: bool) -> (&'static str, &'static str) {
        match self {
            Self::Help => ("Show help", "F1"),
            Self::Login => ("Add a model", ""),
            Self::Mods => ("Manage Mods", "F2"),
            Self::Models => ("Select models", "F8"),
            Self::Efforts => ("Set effort", "Shift+Tab"),
            Self::SetReason(_) => ("", ""),
            Self::Context => ("Toggle context", "F3"),
            Self::Logs => ("View logs", "F4"),
            Self::Usage => ("Tokens and cache", ""),
            Self::Sidebar => ("Toggle sidebar", "F7"),
            Self::New => ("New session", "Ctrl+L"),
            Self::Resume => ("Switch sessions", ""),
            Self::Reload => ("Rescan Mods", ""),
            Self::LogLevel => ("Set log level", ""),
            Self::SetLevel(level) => (
                match level {
                    LevelFilter::OFF => "Stop logging",
                    LevelFilter::ERROR => "Errors only",
                    LevelFilter::WARN => "Warnings + errors",
                    LevelFilter::INFO => "Info (default)",
                    LevelFilter::DEBUG => "Include debug",
                    LevelFilter::TRACE => "Include traces",
                },
                "",
            ),
            Self::Cancel if popup => ("Stop instance", "Ctrl+X"),
            Self::Cancel => ("Stop task", "Esc / Ctrl+X"),
            Self::Close => ("Close panel", "Esc"),
            Self::Quit => ("Stop and quit", "Ctrl+D"),
        }
    }

    pub fn shortcut(key: KeyEvent) -> Option<Self> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        Some(match key.code {
            KeyCode::F(1) => Self::Help,
            KeyCode::F(2) => Self::Mods,
            KeyCode::F(3) => Self::Context,
            KeyCode::F(4) => Self::Logs,
            KeyCode::F(7) => Self::Sidebar,
            KeyCode::F(8) => Self::Models,
            KeyCode::Char('d') if ctrl => Self::Quit,
            KeyCode::Char('l') if ctrl => Self::New,
            KeyCode::Char('x') if ctrl => Self::Cancel,
            _ => return None,
        })
    }
}

impl App {
    pub(super) fn begin_command(&mut self) {
        if self.draft.is_some()
            || (self.popup.is_none() && (self.editor.value.is_empty() || !self.editor.at_start()))
        {
            return;
        }
        self.draft = Some(mem::take(&mut self.editor));
        if let Some(popup) = &self.popup {
            self.editor.options = Some(Self::popup_commands(popup));
        }
    }

    pub(super) fn restore_draft(&mut self) {
        if let Some(draft) = self.draft.take() {
            self.editor = draft;
        }
    }

    pub(super) fn resume_draft_if_unmatched(&mut self) {
        if self.draft.is_none()
            || self.editor.chosen().is_some()
            || self.editor.argument().is_some()
        {
            return;
        }
        let text = mem::take(&mut self.editor.value);
        self.restore_draft();
        if !text.is_empty() {
            self.popup = None;
            self.editor.insert(&text);
        }
    }

    fn popup_commands(popup: &Popup) -> Vec<Command> {
        use Command::*;
        let mut commands = vec![Close];
        if let Dialog::Node(_) = popup.kind {
            commands.extend([Context, Cancel]);
        }
        commands.extend([Help, Login, Mods, Logs, Sidebar, Quit]);
        commands
    }

    pub(super) fn execute(&mut self, command: Command) -> Action {
        match command {
            Command::Help => self.open(Dialog::Help),
            Command::Login => self.start_login(),
            Command::Mods => self.open(Dialog::Manage),
            Command::Models => {
                if matches!(self.popup.as_ref().map(|p| &p.kind), Some(Dialog::Models)) {
                    self.popup = None;
                } else {
                    self.open(Dialog::Models);
                }
            }
            Command::Context => self.details = !self.details,
            Command::Logs if self.logs_visible() => self.popup = None,
            Command::Logs => self.open(Dialog::Logs(Default::default())),
            Command::Usage => self.open(Dialog::Usage),
            Command::Sidebar => self.toggle_sidebar(),
            Command::New => return Action::Request(Request::New),
            Command::Resume => {
                self.list_sequence += 1;
                return Action::Request(Request::List(self.list_sequence));
            }
            Command::Reload => return Action::Request(Request::Reload),
            Command::Efforts | Command::LogLevel => self.complete(command),
            Command::SetReason(reason) => return Action::Request(Request::SetReason(reason)),
            Command::SetLevel(level) => return Action::LogLevel(level),
            Command::Cancel => {
                let node = match self.popup.as_ref().map(|p| &p.kind) {
                    Some(Dialog::Node(id)) => self.current.view.node(*id),
                    None => return Action::Request(Request::CancelTask),
                    _ => None,
                };
                if let Some(node) = node.filter(|node| !node.phase().is_terminal()) {
                    return Action::Request(Request::Cancel(node.id()));
                }
                self.notice("No active task");
            }
            Command::Close => self.popup = None,
            Command::Quit => return Action::Quit,
        }
        Action::None
    }

    pub(super) fn complete(&mut self, command: Command) {
        let current = match command {
            Command::Efforts => Some(Command::SetReason(self.catalog.reason())),
            Command::LogLevel => Some(Command::SetLevel(self.logs.level)),
            _ => None,
        };
        self.editor.complete(command, current);
    }

    fn toggle_sidebar(&mut self) {
        self.mouse = Mouse::default();
        self.sidebar.visible = !self.sidebar.visible;
    }
}
