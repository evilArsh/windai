use super::command::Command;
use super::dialog::Dialog;
use super::scroll::{List, Scroll};
use super::text::clean;
use super::{Action, App, Request};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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

pub(super) fn scroll(view: &mut Scroll, code: KeyCode) {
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
    fn selection(&self) -> Option<&str> {
        if let Some(popup) = &self.popup {
            popup
                .filter
                .selected()
                .or_else(|| popup.transcript.pane.selected())
        } else {
            self.editor.selected().or_else(|| self.main.pane.selected())
        }
    }

    pub(super) fn copy(&self) -> Action {
        self.selection()
            .map_or(Action::None, |s| Action::Copy(s.to_owned()))
    }

    fn navigate(&mut self, code: KeyCode) {
        if let Some(popup) = &mut self.popup {
            if popup.is_list() {
                if let Some(step) = navigation(code, popup.list.scroll.height) {
                    popup.step(step);
                }
            } else {
                if code == KeyCode::End && matches!(popup.kind, Dialog::Logs(_)) {
                    popup.transcript.pane.selection = None;
                }
                scroll(popup.scroll(), code);
            }
        } else {
            scroll(&mut self.main.pane.scroll, code);
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(popup) = &mut self.popup
            && matches!(popup.kind, Dialog::Sessions(_))
            && self.draft.is_none()
        {
            popup.filter.insert(&clean(text).replace('\n', " "));
            popup.list = List::default();
            return;
        }
        if text.starts_with('/') && !text.starts_with("//") {
            self.begin_command();
        }
        if self.draft.is_none() {
            self.popup = None;
        }
        self.editor.insert(text);
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('?')
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && self.popup.is_none()
            && self.draft.is_none()
            && self.editor.value.is_empty()
        {
            return self.execute(Command::Help);
        }
        if key.code == KeyCode::F(6) {
            self.approvals.reopen(&self.current.approvals);
            return Action::None;
        }
        if key.code == KeyCode::F(5) {
            let transcript = match &mut self.popup {
                Some(popup) if matches!(popup.kind, Dialog::Node(_)) => &mut popup.transcript,
                None => &mut self.main,
                _ => return Action::None,
            };
            if !transcript.toggle_reasoning(&mut self.reasoning, None) {
                self.notice("No reasoning in view");
            }
            return Action::None;
        }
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
                    popup.filter.insert("/");
                    popup.list = List::default();
                } else {
                    self.popup = None;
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
        if key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT))
        {
            return Action::Request(Request::NextReason);
        }
        match key.code {
            KeyCode::F(9) if self.sidebar.visible && self.draft.is_none() => {
                self.sidebar.toggle_tools(&self.current.view);
            }
            KeyCode::Esc if self.editor.argument().is_some() => {
                self.editor = Default::default();
                self.restore_draft();
            }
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
                return self.execute(Command::Cancel);
            }
            KeyCode::Tab => {
                if let Some(command) = self.editor.chosen() {
                    self.complete(command);
                }
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
                if self.editor.chosen().is_some() =>
            {
                match key.code {
                    KeyCode::Down => self.editor.choose(1),
                    KeyCode::PageUp | KeyCode::PageDown => self.editor.page(
                        self.screen.menu.height.saturating_sub(2),
                        key.code == KeyCode::PageDown,
                    ),
                    _ => self.editor.choose(-1),
                }
            }
            KeyCode::Enter
                if key.modifiers.is_empty()
                    && self.sidebar.visible
                    && self.editor.value.is_empty() =>
            {
                self.activate(0)
            }
            KeyCode::Enter if key.modifiers.is_empty() => return self.submit(),
            KeyCode::Up | KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT) => {
                choose(&mut self.sidebar.layers[0].list, key.code);
            }
            KeyCode::PageUp | KeyCode::PageDown => self.navigate(key.code),
            KeyCode::Home | KeyCode::End if ctrl || self.editor.value.is_empty() => {
                self.navigate(key.code)
            }
            _ => {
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
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc if matches!(popup.kind, Dialog::Diagnostics) => self.open(Dialog::Manage),
            KeyCode::Esc => {
                if popup.transcript.pane.selection.take().is_none() {
                    self.popup = None;
                }
            }
            KeyCode::Enter if key.modifiers.is_empty() && popup.is_list() => {
                return self.popup_action();
            }
            KeyCode::Char(' ') if popup.is_list() && !matches!(popup.kind, Dialog::Sessions(_)) => {
                return self.popup_action();
            }
            KeyCode::Tab | KeyCode::Right if tabs => popup.change_tab(1),
            KeyCode::BackTab | KeyCode::Left if tabs => popup.change_tab(-1),
            KeyCode::Char('d' | 'D') if plain && matches!(popup.kind, Dialog::Manage) => {
                self.open(Dialog::Diagnostics)
            }
            KeyCode::Char('r' | 'R') if plain && matches!(popup.kind, Dialog::Diagnostics) => {
                return Action::Request(Request::Reload);
            }
            KeyCode::Char('n' | 'N') if plain && matches!(popup.kind, Dialog::Manage) => {
                return self.start_management(true);
            }
            KeyCode::Char('e' | 'E')
                if plain && matches!(popup.kind, Dialog::Manage | Dialog::Module(_)) =>
            {
                return self.start_management(false);
            }
            KeyCode::Char('j')
                if matches!(popup.kind, Dialog::Sessions(_))
                    && key.modifiers.contains(KeyModifiers::CONTROL) => {}
            KeyCode::Char(_)
            | KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Home
            | KeyCode::End
                if matches!(popup.kind, Dialog::Sessions(_)) =>
            {
                let len = popup.filter.value.len();
                let selected = popup.filter.selection().is_some();
                popup.filter.key(key);
                if selected || popup.filter.value.len() != len {
                    popup.list = List::default();
                }
            }
            KeyCode::Enter
                if key.modifiers.is_empty() || matches!(popup.kind, Dialog::Sessions(_)) => {}
            KeyCode::Char(_)
            | KeyCode::Enter
            | KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Left
            | KeyCode::Right => {
                self.popup = None;
                self.editor.key(key);
            }
            code => self.navigate(code),
        }
        Action::None
    }
}
