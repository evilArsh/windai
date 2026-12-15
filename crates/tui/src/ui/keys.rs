use super::command::Command;
use super::dialog::Dialog;
use super::layout::Focus;
use super::scroll::{List, Scroll};
use super::text::clean;
use super::{Action, App};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

fn navigation(code: KeyCode, height: usize) -> Option<isize> {
    let page = height.saturating_sub(1).max(1) as isize;
    match code {
        KeyCode::Up => Some(-1),
        KeyCode::Down => Some(1),
        KeyCode::PageUp => Some(-page),
        KeyCode::PageDown => Some(page),
        KeyCode::Home => Some(isize::MIN),
        KeyCode::End => Some(isize::MAX),
        _ => None,
    }
}

fn scroll(view: &mut Scroll, code: KeyCode) {
    if let Some(step) = navigation(code, view.height) {
        view.move_by(step);
    }
}

fn choose(list: &mut List, code: KeyCode) {
    if let Some(step) = navigation(code, list.scroll.height) {
        list.step(step);
    }
}

impl App {
    pub(super) fn cycle_focus(&mut self, backwards: bool) {
        let layers = if self.sidebar.hidden && !self.screen.compact() {
            0
        } else {
            self.sidebar.layers.len()
        };
        let current = match self.focus {
            Focus::Input => 0,
            Focus::Layer(i) => i + 1,
            Focus::Main => layers + 1,
        };
        let step = if backwards { layers + 1 } else { 1 };
        self.focus = match (current + step) % (layers + 2) {
            0 => Focus::Input,
            i if i > layers => Focus::Main,
            i => Focus::Layer(i - 1),
        };
    }

    pub(super) fn selection(&self) -> Option<&str> {
        if let Some(popup) = &self.popup {
            popup.transcript.pane.selected()
        } else if let Some(range) = self.editor.selection() {
            self.editor.value.get(range)
        } else {
            self.main.pane.selected()
        }
    }

    pub(super) fn copy(&mut self) -> Action {
        if let Some(text) = self.selection() {
            return Action::Copy(text.to_owned());
        }
        self.notice("拖动鼠标选中文字后按 Ctrl+C 复制");
        Action::None
    }

    pub(super) fn navigate(&mut self, code: KeyCode) {
        if let Some(popup) = &mut self.popup {
            if popup.is_list() {
                choose(&mut popup.list, code);
            } else {
                if code == KeyCode::End && matches!(popup.kind, Dialog::Logs(_)) {
                    popup.transcript.pane.selection = None;
                }
                scroll(popup.scroll(), code);
            }
        } else if let Focus::Layer(i) = self.focus {
            choose(&mut self.sidebar.layers[i].list, code);
        } else {
            scroll(&mut self.main.pane.scroll, code);
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(popup) = &mut self.popup
            && matches!(popup.kind, Dialog::Sessions(_))
            && self.draft.is_none()
        {
            popup.filter.push_str(&clean(text).replace('\n', " "));
            popup.list = List::default();
            return;
        }
        if text.starts_with('/') && !text.starts_with("//") {
            self.begin_command();
        }
        if self.draft.is_none() {
            self.popup = None;
        }
        self.focus = Focus::Input;
        self.editor.insert(text);
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(command) = Command::shortcut(key) {
            self.restore_draft();
            return self.execute(command);
        }
        if key.code == KeyCode::Char('/')
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            if self.draft.is_some() && self.editor.value == "/" {
                self.restore_draft();
                if let Some(popup) = &mut self.popup
                    && matches!(popup.kind, Dialog::Sessions(_))
                {
                    popup.filter.push('/');
                    popup.list = List::default();
                } else {
                    self.popup = None;
                    self.focus = Focus::Input;
                    self.editor
                        .insert(if self.editor.at_start() { "//" } else { "/" });
                }
                return Action::None;
            }
            self.begin_command();
        }
        if self.popup.is_some() && self.draft.is_none() {
            return self.popup_key(key);
        }
        match key.code {
            KeyCode::Esc => {
                if self.draft.is_some() {
                    self.restore_draft();
                    if self.popup.is_some() {
                        return Action::None;
                    }
                } else {
                    self.editor.key(key);
                }
                self.main.pane.selection = None;
                self.focus = Focus::Input;
                return self.execute(Command::Cancel);
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::PageUp
            | KeyCode::PageDown
                if self.focus == Focus::Input && self.editor.chosen().is_some() =>
            {
                match key.code {
                    KeyCode::Tab => self.editor.complete(self.logs.level),
                    KeyCode::Down => self.editor.choose(1),
                    KeyCode::PageUp | KeyCode::PageDown => self.editor.page(
                        self.screen.menu.height.saturating_sub(2),
                        key.code == KeyCode::PageDown,
                    ),
                    _ => self.editor.choose(-1),
                }
            }
            KeyCode::Tab | KeyCode::BackTab if self.draft.is_none() => self.cycle_focus(
                key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT),
            ),
            KeyCode::Enter if key.modifiers.is_empty() => match self.focus {
                Focus::Input => return self.submit(),
                Focus::Layer(i) => self.activate(i),
                Focus::Main => (),
            },
            KeyCode::PageUp | KeyCode::PageDown => self.navigate(key.code),
            KeyCode::Home | KeyCode::End if ctrl || self.editor.value.is_empty() => {
                self.navigate(key.code)
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End
                if self.focus != Focus::Input =>
            {
                self.navigate(key.code)
            }
            _ => {
                self.focus = Focus::Input;
                self.editor.key(key);
                if self.draft.is_some() && !self.editor.value.starts_with('/') {
                    self.restore_draft();
                }
            }
        }
        Action::None
    }

    fn popup_key(&mut self, key: KeyEvent) -> Action {
        let Some(popup) = &mut self.popup else {
            return Action::None;
        };
        let tabs = popup.has_tabs();
        match key.code {
            KeyCode::Esc => {
                if popup.transcript.pane.selection.take().is_none() {
                    self.popup = None;
                }
            }
            KeyCode::Enter if popup.is_list() => return self.popup_action(),
            KeyCode::Char(' ') if tabs && popup.is_list() => return self.popup_action(),
            KeyCode::Tab | KeyCode::Right if tabs => popup.change_tab(1),
            KeyCode::BackTab | KeyCode::Left if tabs => popup.change_tab(-1),
            KeyCode::Char(c) if matches!(popup.kind, Dialog::Sessions(_)) => {
                if !key.modifiers.contains(KeyModifiers::CONTROL) {
                    popup.filter.push(c);
                    popup.list = List::default();
                }
            }
            KeyCode::Backspace if matches!(popup.kind, Dialog::Sessions(_)) => {
                if let Some((i, _)) = popup.filter.grapheme_indices(true).next_back() {
                    popup.filter.truncate(i);
                    popup.list = List::default();
                }
            }
            KeyCode::Char(c @ ('y' | 'Y' | 'n' | 'N'))
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && matches!(popup.kind, Dialog::Node(id) if self.current.view.node(id).is_some_and(|n| n.phase().is_suspended())) =>
            {
                return self.execute(if c.eq_ignore_ascii_case(&'y') {
                    Command::Approve
                } else {
                    Command::Deny
                });
            }
            KeyCode::Char(_)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.popup = None;
                self.focus = Focus::Input;
                self.editor.key(key);
            }
            code => self.navigate(code),
        }
        Action::None
    }
}
