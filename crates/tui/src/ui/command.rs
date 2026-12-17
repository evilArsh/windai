use super::dialog::{Dialog, Popup};
use super::mouse::Mouse;
use super::{Action, App};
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
    Context,
    Logs,
    Usage,
    Sidebar,
    Tools,
    New,
    Resume,
    Reload,
    LogLevel,
    SetLevel(LevelFilter),
    Cancel,
    Close,
    Open,
    Quit,
}

impl Command {
    pub const MAIN: &'static [Self] = &[
        Self::Help,
        Self::Init,
        Self::Mods,
        Self::Context,
        Self::Logs,
        Self::Sidebar,
        Self::Tools,
        Self::New,
        Self::Resume,
        Self::Cancel,
        Self::Quit,
        Self::Reload,
        Self::LogLevel,
        Self::Usage,
        Self::Open,
    ];

    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Self::SetLevel(level) => format!("{} {level}", Self::LogLevel.as_ref()).into(),
            _ => self.as_ref().into(),
        }
    }

    pub fn description(self, popup: bool) -> (&'static str, &'static str) {
        match self {
            Self::Help => ("使用帮助", "F1"),
            Self::Init => ("配置语言模型", ""),
            Self::Mods => ("管理 Mod 和模型", "F2"),
            Self::Context => ("展开或折叠系统上下文和资源更新", "F3"),
            Self::Logs => ("运行日志", "F4"),
            Self::Usage => ("主节点最近一次请求的用量", ""),
            Self::Sidebar => ("切换侧栏", "F7"),
            Self::Tools => ("工具结果", ""),
            Self::New => ("新建会话", ""),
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
            Self::Open if popup => ("执行列表选中项", "Enter"),
            Self::Open => ("打开所选实例", ""),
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
            KeyCode::Char('d') if ctrl => Self::Quit,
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
        if popup.is_list() {
            commands.push(Open);
        }
        commands.extend([Help, Init, Mods, Logs, Sidebar, Quit]);
        commands
    }

    pub(super) fn execute(&mut self, command: Command) -> Action {
        match command {
            Command::Help => self.open(Dialog::Help),
            Command::Init => self.start_init(),
            Command::Mods => self.open(Dialog::Manage),
            Command::Context => self.details = !self.details,
            Command::Logs
                if matches!(self.popup.as_ref().map(|p| &p.kind), Some(Dialog::Logs(_))) =>
            {
                self.popup = None
            }
            Command::Logs => self.open_logs(),
            Command::Usage => self.open(Dialog::Usage),
            Command::Sidebar => self.toggle_sidebar(),
            Command::Tools => {
                let items = self.main.tool_items();
                if items.is_empty() {
                    self.notice("没有工具结果");
                } else {
                    self.open(Dialog::Tools(items));
                }
            }
            Command::New => return Action::Request(Request::New),
            Command::Resume => return Action::Request(Request::List),
            Command::Reload => return Action::Request(Request::Reload),
            Command::LogLevel => self.editor.show_levels(self.logs.level),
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
            Command::Open if self.popup.is_some() => return self.popup_action(),
            Command::Open => {
                self.activate(0);
                if self.popup.is_none() {
                    self.notice("没有实例");
                }
            }
            Command::Quit => return Action::Quit,
        }
        Action::None
    }

    fn toggle_sidebar(&mut self) {
        self.mouse = Mouse::default();
        self.sidebar.visible = Some(self.screen.sidebar.is_empty());
    }
}
