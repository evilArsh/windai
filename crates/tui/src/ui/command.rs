use super::dialog::{Dialog, Popup};
use super::input::Editor;
use super::layout::Focus;
use super::mouse::Mouse;
use super::{Action, App};
use crate::backend::Request;
use agent::tree::Spawn;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::borrow::Cow;
use std::mem;
use strum::AsRefStr;
use tracing::level_filters::LevelFilter;

#[derive(AsRefStr, Clone, Copy, Debug, PartialEq, Eq)]
#[strum(serialize_all = "lowercase", prefix = "/")]
pub enum Command {
    Help,
    Mods,
    Context,
    Logs,
    Sidebar,
    Tools,
    New,
    Resume,
    Reload,
    LogLevel,
    #[strum(serialize = "loglevel")]
    SetLevel(LevelFilter),
    Cancel,
    Copy,
    Approvals,
    Approve,
    Deny,
    Close,
    Open,
    Select,
    Clear,
    Newline,
    PageUp,
    PageDown,
    Top,
    Bottom,
    Next,
    Previous,
    Quit,
}

impl Command {
    pub const MAIN: &'static [Self] = &[
        Self::Help,
        Self::Mods,
        Self::Context,
        Self::Logs,
        Self::Sidebar,
        Self::Tools,
        Self::New,
        Self::Resume,
        Self::Cancel,
        Self::Copy,
        Self::Approvals,
        Self::Quit,
        Self::Reload,
        Self::LogLevel,
        Self::Top,
        Self::Bottom,
        Self::PageUp,
        Self::PageDown,
        Self::Next,
        Self::Previous,
        Self::Open,
        Self::Select,
        Self::Clear,
        Self::Newline,
    ];

    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Self::SetLevel(level) => format!("{} {level}", self.as_ref()).into(),
            _ => self.as_ref().into(),
        }
    }

    pub fn description(self, popup: bool) -> (&'static str, &'static str) {
        match self {
            Self::Help => ("使用帮助", "F1"),
            Self::Mods => ("管理 Mod 和模型", "F2"),
            Self::Context => ("展开或折叠系统上下文", "F3"),
            Self::Logs => ("查看运行日志", "F4"),
            Self::Sidebar => ("显示或隐藏侧栏", "Ctrl+B"),
            Self::Tools => ("展开或收起工具结果", ""),
            Self::New => ("新建会话，原任务继续", ""),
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
            Self::Approvals => ("查看待审批的调用", ""),
            Self::Approve => ("允许此调用", "Y"),
            Self::Deny => ("拒绝此调用", "N"),
            Self::Close => ("关闭弹窗", "Esc"),
            Self::Open if popup => ("执行所选操作", "Enter"),
            Self::Open => ("打开所选实例或 Mod", "侧栏 Enter"),
            Self::Select => ("全选草稿", "Ctrl+A"),
            Self::Clear => ("清空草稿", "Ctrl+U"),
            Self::Newline => ("插入换行", "Alt+Enter / Ctrl+J"),
            Self::PageUp => ("向上翻页", "PgUp"),
            Self::PageDown => ("向下翻页", "PgDn"),
            Self::Next if popup => ("下一页签", "Tab / →"),
            Self::Previous if popup => ("上一页签", "Shift+Tab / ←"),
            Self::Copy => ("复制选区", "Ctrl+C"),
            Self::Top => ("滚到开头", "Home"),
            Self::Bottom => ("跟随最新消息", "End"),
            Self::Next => ("下一面板", "Tab"),
            Self::Previous => ("上一面板", "Shift+Tab"),
            Self::Quit => ("停止并退出", "Ctrl+D / Ctrl+C×2"),
        }
    }

    pub fn shortcut(key: KeyEvent) -> Option<Self> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        Some(match key.code {
            KeyCode::F(1) => Self::Help,
            KeyCode::F(2) => Self::Mods,
            KeyCode::F(3) => Self::Context,
            KeyCode::F(4) => Self::Logs,
            KeyCode::Char('b') if ctrl => Self::Sidebar,
            KeyCode::Char('d') if ctrl => Self::Quit,
            KeyCode::Char('x') if ctrl => Self::Cancel,
            _ => return None,
        })
    }
}

impl App {
    pub(super) fn begin_command(&mut self) {
        if self.draft.is_some()
            || (self.popup.is_none()
                && self.focus == Focus::Input
                && (self.editor.value.is_empty() || !self.editor.at_start()))
        {
            return;
        }
        self.draft = Some((mem::take(&mut self.editor), self.focus));
        self.focus = Focus::Input;
        if let Some(popup) = &self.popup {
            self.editor.options = Some(self.popup_commands(popup));
        }
    }

    pub(super) fn restore_draft(&mut self) {
        if let Some((draft, focus)) = self.draft.take() {
            self.editor = draft;
            self.focus = focus;
        }
    }

    fn popup_commands(&self, popup: &Popup) -> Vec<Command> {
        use Command::*;
        let mut commands = vec![Close];
        if let Dialog::Node(id) = popup.kind {
            if self
                .current
                .view
                .node(id)
                .is_some_and(|n| n.phase().is_suspended())
            {
                commands.extend([Approve, Deny]);
            }
            commands.extend([Context, Cancel]);
        }
        if popup.has_tabs() {
            commands.extend([Next, Previous]);
        }
        if popup.is_list() {
            commands.push(Open);
        } else {
            commands.push(Copy);
        }
        commands.extend([
            Top, Bottom, PageUp, PageDown, Help, Mods, Logs, Sidebar, Quit,
        ]);
        commands
    }

    pub(super) fn execute(&mut self, command: Command) -> Action {
        match command {
            Command::Help => self.open(Dialog::Help),
            Command::Mods => self.open(Dialog::Manage),
            Command::Context => self.details = !self.details,
            Command::Logs
                if matches!(self.popup.as_ref().map(|p| &p.kind), Some(Dialog::Logs(_))) =>
            {
                self.popup = None
            }
            Command::Logs => self.open_logs(),
            Command::Sidebar => self.toggle_sidebar(),
            Command::Tools => {
                let items = self.main.tool_items();
                if items.is_empty() {
                    self.notice("当前会话暂无工具结果");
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
                self.notice("没有正在运行的任务");
            }
            Command::Approvals => {
                if let Some(node) = self
                    .current
                    .view
                    .nodes
                    .iter()
                    .find(|node| node.phase().is_suspended())
                {
                    self.open(Dialog::Node(node.id()));
                } else {
                    self.notice("暂无待审批的调用");
                }
            }
            Command::Approve | Command::Deny => {
                if let Some(Dialog::Node(id)) = self.popup.as_ref().map(|p| &p.kind)
                    && let Some(node) = self
                        .current
                        .view
                        .node(*id)
                        .filter(|n| n.phase().is_suspended())
                    && let Some(call_id) = node.spawn().and_then(Spawn::call_id)
                {
                    return Action::Request(Request::Decide {
                        node: *id,
                        call_id: call_id.to_owned(),
                        allow: command == Command::Approve,
                    });
                }
                self.notice("此调用已无需审批");
            }
            Command::Close => self.popup = None,
            Command::Open if self.popup.is_some() => return self.popup_action(),
            Command::Open => {
                let index = match self.focus {
                    Focus::Layer(i) => i,
                    _ => 0,
                };
                self.activate(index);
                if self.popup.is_none() {
                    self.notice("当前面板暂无可打开的条目");
                }
            }
            Command::Copy => return self.copy(),
            Command::Select | Command::Clear | Command::Newline => {
                self.focus = Focus::Input;
                match command {
                    Command::Select => self.editor.select(0, self.editor.value.len()),
                    Command::Clear => self.editor = Editor::default(),
                    _ => self.editor.insert("\n"),
                }
            }
            Command::Top => self.navigate(KeyCode::Home),
            Command::Bottom => self.navigate(KeyCode::End),
            Command::PageUp => self.navigate(KeyCode::PageUp),
            Command::PageDown => self.navigate(KeyCode::PageDown),
            Command::Next | Command::Previous => {
                let back = command == Command::Previous;
                if let Some(popup) = &mut self.popup {
                    if popup.has_tabs() {
                        popup.change_tab(if back { -1 } else { 1 });
                    }
                } else {
                    self.cycle_focus(back);
                }
            }
            Command::Quit => return Action::Quit,
        }
        Action::None
    }

    fn toggle_sidebar(&mut self) {
        self.mouse = Mouse::default();
        let focused = matches!(self.focus, Focus::Layer(_));
        if self.screen.compact() {
            self.sidebar.hidden = false;
            self.focus = if focused {
                Focus::Input
            } else {
                Focus::Layer(0)
            };
        } else {
            self.sidebar.hidden = !self.sidebar.hidden;
            if self.sidebar.hidden && focused {
                self.focus = Focus::Input;
            }
        }
    }
}
