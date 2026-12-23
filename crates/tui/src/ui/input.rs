use super::REASONS;
use super::command::Command;
use super::scroll::Scroll;
use super::text::{Document, clean};
use super::theme::{TEXT, fg};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Span;
use std::ops::Range;
use tracing::level_filters::LevelFilter;
use unicode_segmentation::UnicodeSegmentation;

const LEVELS: [LevelFilter; 6] = [
    LevelFilter::INFO,
    LevelFilter::WARN,
    LevelFilter::ERROR,
    LevelFilter::DEBUG,
    LevelFilter::TRACE,
    LevelFilter::OFF,
];

#[derive(Default)]
pub struct Editor {
    pub value: String,
    cursor: usize,
    // Only file buffers with control characters need a raw-to-display map
    offsets: Vec<(usize, usize)>,
    anchor: Option<usize>,
    pub choice: usize,
    pub options: Option<Vec<Command>>,
    pub doc: Document,
    pub scroll: Scroll,
    reveal: bool,
    dirty: bool,
}

impl Editor {
    pub fn at_start(&self) -> bool {
        self.cursor == 0 || self.selection().is_some_and(|range| range.start == 0)
    }

    pub fn argument(&self) -> Option<(Command, &str)> {
        if self.options.is_some() {
            return None;
        }
        let (name, arg) = self.value.split_once(char::is_whitespace)?;
        let command = [Command::Efforts, Command::LogLevel]
            .into_iter()
            .find(|command| name.eq_ignore_ascii_case(command.as_ref()))?;
        Some((command, arg.trim()))
    }

    pub fn commands(&self) -> Vec<Command> {
        if !self.value.starts_with('/') {
            return Vec::new();
        }
        if let Some((command, arg)) = self.argument() {
            let prefix = arg.to_ascii_lowercase();
            if command == Command::Efforts {
                return REASONS
                    .iter()
                    .copied()
                    .filter(|level| level.label().starts_with(&prefix))
                    .map(Command::SetReason)
                    .collect();
            }
            return LEVELS
                .into_iter()
                .filter(|level| level.to_string().starts_with(&prefix))
                .map(Command::SetLevel)
                .collect();
        }
        let prefix = self.value.to_ascii_lowercase();
        self.options
            .as_deref()
            .unwrap_or(Command::MAIN)
            .iter()
            .copied()
            .filter(|cmd| cmd.name().starts_with(&prefix))
            .collect()
    }

    pub fn chosen(&self) -> Option<Command> {
        self.commands().get(self.choice).copied()
    }

    pub fn menu_start(&self, height: u16, count: usize) -> usize {
        let height = usize::from(height);
        self.choice
            .saturating_sub(height / 2)
            .min(count.saturating_sub(height))
    }

    pub fn page(&mut self, height: u16, down: bool) {
        let by = usize::from(height.max(1));
        self.choice = if down {
            (self.choice + by).min(self.commands().len().saturating_sub(1))
        } else {
            self.choice.saturating_sub(by)
        };
    }

    pub fn choose(&mut self, step: isize) {
        let count = self.commands().len();
        if count > 0 {
            self.choice = (self.choice as isize + step).rem_euclid(count as isize) as usize;
        }
    }

    pub fn complete(&mut self, command: Command, current: Option<Command>) {
        self.select(0, self.value.len());
        self.insert(&command.name());
        if let Some(current) = current {
            self.insert(" ");
            self.choice = self
                .commands()
                .iter()
                .position(|&item| item == current)
                .unwrap_or_default();
        }
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let a = self.anchor?;
        (a != self.cursor).then(|| a.min(self.cursor)..a.max(self.cursor))
    }

    pub fn selected(&self) -> Option<&str> {
        self.value.get(self.selection()?)
    }

    pub fn select(&mut self, anchor: usize, cursor: usize) {
        self.anchor = Some(anchor.min(self.value.len()));
        self.cursor = cursor.min(self.value.len());
        self.reveal = true;
    }

    fn jump(&mut self, to: usize, select: bool) {
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to.min(self.value.len());
        self.reveal = true;
    }

    fn previous(&self) -> usize {
        self.value[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.cursor
            + self.value[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    fn line_end(&self) -> usize {
        self.value[self.cursor..]
            .find(['\r', '\n'])
            .map_or(self.value.len(), |i| i + self.cursor)
    }

    fn previous_word(&self) -> usize {
        self.value[..self.cursor]
            .grapheme_indices(true)
            .rev()
            .skip_while(|(_, g)| g.trim().is_empty())
            .take_while(|(_, g)| !g.trim().is_empty())
            .last()
            .map_or(0, |(i, _)| i)
    }

    fn next_word(&self) -> usize {
        self.value[self.cursor..]
            .grapheme_indices(true)
            .skip_while(|(_, g)| g.trim().is_empty())
            .find(|(_, g)| g.trim().is_empty())
            .map_or(self.value.len(), |(i, _)| i + self.cursor)
    }

    pub fn insert(&mut self, text: &str) {
        let text = clean(text);
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let cursor = range.start + text.len();
        self.value.replace_range(range, &text);
        self.jump(cursor, false);
        self.dirty = true;
        self.choice = 0;
    }

    pub fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let code = match key.code {
            KeyCode::Char('a') if ctrl => KeyCode::Home,
            KeyCode::Char('e') if ctrl => KeyCode::End,
            KeyCode::Char('b') if ctrl => KeyCode::Left,
            KeyCode::Char('f') if ctrl => KeyCode::Right,
            KeyCode::Char('p') if ctrl => KeyCode::Up,
            KeyCode::Char('n') if ctrl => KeyCode::Down,
            KeyCode::Char('h') if ctrl => KeyCode::Backspace,
            KeyCode::Char('j') if ctrl => KeyCode::Enter,
            code => code,
        };
        match code {
            KeyCode::Char('u') if ctrl => *self = Self::default(),
            KeyCode::Char('k' | 'w') if ctrl => {
                if self.selection().is_none() {
                    self.anchor = Some(if code == KeyCode::Char('w') {
                        self.previous_word()
                    } else {
                        self.line_end().max(self.next())
                    });
                }
                self.insert("");
            }
            KeyCode::Char('b') if alt => self.jump(self.previous_word(), shift),
            KeyCode::Char('f') if alt => self.jump(self.next_word(), shift),
            KeyCode::Enter if ctrl || shift || alt => self.insert("\n"),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(&c.to_string()),
            KeyCode::Backspace | KeyCode::Delete => {
                if self.selection().is_none() {
                    self.anchor = Some(if code == KeyCode::Backspace {
                        self.previous()
                    } else {
                        self.next()
                    });
                }
                self.insert("");
            }
            KeyCode::Left => self.jump(self.previous(), shift),
            KeyCode::Right => self.jump(self.next(), shift),
            KeyCode::Home => self.jump(
                self.value[..self.cursor]
                    .rfind(['\n', '\r'])
                    .map_or(0, |i| i + 1),
                shift,
            ),
            KeyCode::End => self.jump(self.line_end(), shift),
            KeyCode::Up | KeyCode::Down => {
                if self.dirty {
                    self.layout(self.doc.width() as u16);
                }
                let (row, col) = self.doc.position(self.display_offset(self.cursor));
                let next = if code == KeyCode::Up {
                    row.saturating_sub(1)
                } else {
                    row + 1
                };
                self.jump(self.raw_offset(self.doc.hit(next, col).start), shift);
            }
            KeyCode::Esc if self.selection().is_some() => self.clear_selection(),
            KeyCode::Esc if self.value.starts_with('/') && !self.value.starts_with("//") => {
                *self = Self::default()
            }
            _ => (),
        }
    }

    fn display_offset(&self, raw: usize) -> usize {
        let n = self.offsets.partition_point(|&(at, _)| at <= raw);
        self.offsets
            .get(n.saturating_sub(1))
            .map_or(raw, |&(_, display)| display)
    }

    fn raw_offset(&self, display: usize) -> usize {
        let n = self.offsets.partition_point(|&(_, at)| at <= display);
        self.offsets
            .get(n.saturating_sub(1))
            .map_or(display, |&(raw, _)| raw)
    }

    pub fn layout(&mut self, width: u16) -> usize {
        if self.dirty || self.doc.width() != usize::from(width.max(1)) {
            self.doc = Document::new(width);
            self.offsets.clear();
            let text = clean(&self.value);
            if matches!(text, std::borrow::Cow::Owned(_)) {
                let mut display = 0;
                for (at, unit) in self.value.grapheme_indices(true) {
                    self.offsets.push((at, display));
                    display += clean(unit).len();
                }
                self.offsets.push((self.value.len(), display));
            }
            self.doc.raw(&format!("{text} "), fg(TEXT));
            self.dirty = false;
            self.reveal = true;
        }
        self.doc.len()
    }

    pub fn draw_masked(&self, frame: &mut Frame, area: Rect, focused: bool) {
        if area.is_empty() {
            return;
        }
        let width = usize::from(area.width);
        let count = self.value.graphemes(true).count().min(width);
        frame.render_widget(Span::styled("•".repeat(count), fg(TEXT)), area);
        if focused {
            let column = self.value[..self.cursor]
                .graphemes(true)
                .count()
                .min(width - 1);
            frame.set_cursor_position((area.x + column as u16, area.y));
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        if area.is_empty() {
            return;
        }
        let (row, col) = self.doc.position(self.display_offset(self.cursor));
        self.scroll.update(self.doc.len(), area.height);
        if self.reveal {
            self.scroll.reveal(row);
            self.reveal = false;
        }
        let top = self.scroll.top;
        if !self.value.is_empty() {
            let selected = self
                .selection()
                .map(|r| self.display_offset(r.start)..self.display_offset(r.end));
            self.doc.draw(frame, area, top, selected);
            self.scroll.draw(frame, area);
        }
        if focused && (top..top + self.scroll.height).contains(&row) {
            frame.set_cursor_position((
                area.x + (col as u16).min(area.width - 1),
                area.y + (row - top) as u16,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_exposes_the_action_without_completing_text() {
        let mut editor = Editor::default();
        editor.insert("/q");
        assert_eq!(editor.chosen(), Some(Command::Quit));
        editor.key(KeyCode::Backspace.into());
        editor.insert("re");
        assert_eq!(editor.chosen(), Some(Command::Resume));
        editor.choose(-1);
        assert_eq!(editor.chosen(), Some(Command::Reload));
        editor.complete(editor.chosen().unwrap(), None);
        assert_eq!(editor.value, "/reload");
    }

    #[test]
    fn edits_whole_graphemes_and_multiline_paste() {
        let mut editor = Editor::default();
        editor.insert("one\r\nＡ👩‍💻e\u{301}");
        editor.key(KeyCode::Left.into());
        editor.key(KeyCode::Backspace.into());
        assert_eq!(editor.value, "one\nＡe\u{301}");
        editor.key(KeyCode::Delete.into());
        assert_eq!(editor.value, "one\nＡ");
        editor.select(4, 7);
        editor.insert("Ｂ");
        assert_eq!(editor.value, "one\nＢ");
        assert_eq!(editor.layout(3), 2);
    }

    #[test]
    fn shell_editing_keys_respect_logical_lines_words_and_graphemes() {
        let mut editor = Editor::default();
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        editor.insert("alpha β\nＡＢ 👩‍💻Ｃ");
        editor.layout(32);
        editor.key(ctrl('a'));
        editor.key(ctrl('p'));
        assert_eq!(editor.cursor, 0);
        editor.key(ctrl('n'));
        assert_eq!(editor.cursor, "alpha β\n".len());
        editor.key(alt('f'));
        assert_eq!(editor.cursor, "alpha β\nＡＢ".len());
        editor.key(alt('b'));
        editor.key(ctrl('w'));
        assert_eq!(editor.value, "alpha ＡＢ 👩‍💻Ｃ");
        editor.key(alt('f'));
        editor.key(ctrl('f'));
        editor.key(ctrl('f'));
        editor.key(ctrl('h'));
        assert_eq!(editor.value, "alpha ＡＢ Ｃ");
        editor.key(ctrl('k'));
        assert_eq!(editor.value, "alpha ＡＢ ");
        editor.key(ctrl('u'));
        assert!(editor.value.is_empty());
    }
}
