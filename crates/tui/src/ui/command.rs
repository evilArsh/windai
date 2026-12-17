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
    Init,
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
        Self::Init,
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
            Self::Help => ("使用帮助", "F1"),
            Self::Init => ("配置语言模型", ""),
            Self::Mods => ("管理 Mod 和模型", "F2"),
            Self::Models => ("快速选择模型", "F8"),
            Self::Efforts => ("选择思考级别", "Shift+Tab"),
            Self::SetReason(_) => ("", ""),
            Self::Context => ("展开或折叠系统上下文和资源更新", "F3"),
            Self::Logs => ("运行日志", "F4"),
            Self::Usage => ("查看会话用量和缓存命中率", ""),
            Self::Sidebar => ("切换侧栏", "F7"),
            Self::New => ("新建会话", "Ctrl+L"),
            Self::Resume => ("切换会话", ""),
            Self::Reload => ("重新扫描 Mod", ""),
            Self::LogLevel => ("设置日志等级", ""),
            Self::SetLevel(level) => (
                match level {
                    LevelFilter::OFF => "停止接收新日志",
                    LevelFilter::ERROR => "仅错误",
                    LevelFilter::WARN => "警告和错误",
                    LevelFilter::INFO => "常规运行信息（默认）",
                    LevelFilter::DEBUG => "包含调试信息",
                    LevelFilter::TRACE => "包含追踪事件",
                },
                "",
            ),
            Self::Cancel if popup => ("中止当前实例", "Ctrl+X"),
            Self::Cancel => ("中止当前任务", "Esc / Ctrl+X"),
            Self::Close => ("关闭弹窗", "Esc"),
            Self::Quit => ("停止并退出", "Ctrl+D"),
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

    fn popup_commands(popup: &Popup) -> Vec<Command> {
        use Command::*;
        let mut commands = vec![Close];
        if let Dialog::Node(_) = popup.kind {
            commands.extend([Context, Cancel]);
        }
        commands.extend([Help, Init, Mods, Logs, Sidebar, Quit]);
        commands
    }

    pub(super) fn execute(&mut self, command: Command) -> Action {
        match command {
            Command::Help => self.open(Dialog::Help),
            Command::Init => self.start_init(),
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
            Command::Resume => return Action::Request(Request::List),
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
                self.notice("没有运行中的任务");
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
