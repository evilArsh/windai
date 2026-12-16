use super::command::Command;
use super::scroll::Scroll;
use super::text::{Document, clean};
use super::theme::{MUTED, TEXT, fg};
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

    pub fn level_argument(&self) -> Option<&str> {
        if self.options.is_some() {
            return None;
        }
        let (cmd, arg) = self.value.split_once(char::is_whitespace)?;
        cmd.eq_ignore_ascii_case("/loglevel").then(|| arg.trim())
    }

    pub fn commands(&self) -> Vec<Command> {
        if !self.value.starts_with('/') {
            return Vec::new();
        }
        if let Some(arg) = self.level_argument() {
            let prefix = arg.to_ascii_lowercase();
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

    pub fn show_levels(&mut self, level: LevelFilter) {
        *self = Self::default();
        self.insert("/loglevel ");
        self.choice = LEVELS
            .iter()
            .position(|item| *item == level)
            .unwrap_or_default();
    }

    pub fn complete(&mut self, level: LevelFilter) {
        if let Some(cmd) = self.chosen() {
            if cmd == Command::LogLevel {
                self.show_levels(level);
            } else {
                self.select(0, self.value.len());
                self.insert(&cmd.name());
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let a = self.anchor?;
        (a != self.cursor).then(|| a.min(self.cursor)..a.max(self.cursor))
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
        match key.code {
            KeyCode::Char('a') if ctrl => self.select(0, self.value.len()),
            KeyCode::Char('u') if ctrl => *self = Self::default(),
            KeyCode::Enter | KeyCode::Char('j')
                if ctrl || shift || key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.insert("\n")
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.insert(&c.to_string())
            }
            KeyCode::Backspace | KeyCode::Delete => {
                if self.selection().is_none() {
                    self.anchor = Some(if key.code == KeyCode::Backspace {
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
                self.value[..self.cursor].rfind('\n').map_or(0, |i| i + 1),
                shift,
            ),
            KeyCode::End => self.jump(
                self.value[self.cursor..]
                    .find('\n')
                    .map_or(self.value.len(), |i| i + self.cursor),
                shift,
            ),
            KeyCode::Up | KeyCode::Down => {
                let (row, col) = self.doc.position(self.cursor);
                let next = if key.code == KeyCode::Up {
                    row.saturating_sub(1)
                } else {
                    row + 1
                };
                self.jump(self.doc.hit(next, col).start, shift);
            }
            KeyCode::Esc if self.selection().is_some() => self.clear_selection(),
            KeyCode::Esc if self.value.starts_with('/') && !self.value.starts_with("//") => {
                *self = Self::default()
            }
            _ => (),
        }
    }

    pub fn layout(&mut self, width: u16) -> usize {
        if self.dirty || self.doc.width() != usize::from(width.max(1)) {
            self.doc = Document::new(width);
            self.doc.raw(&format!("{} ", self.value), fg(TEXT));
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
            let column = self.value[..self.cursor].graphemes(true).count().min(width - 1);
            frame.set_cursor_position((area.x + column as u16, area.y));
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        if area.is_empty() {
            return;
        }
        let (row, col) = self.doc.position(self.cursor);
        self.scroll.update(self.doc.len(), area.height);
        if self.reveal {
            self.scroll.reveal(row);
            self.reveal = false;
        }
        let top = self.scroll.top;
        if self.value.is_empty() {
            frame.render_widget(Span::styled("输入消息，或按 / 查看指令", fg(MUTED)), area);
        } else {
            self.doc.draw(frame, area, top, self.selection());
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
        editor.complete(LevelFilter::INFO);
        assert_eq!(editor.value, "/reload");
    }

    #[test]
    fn edits_whole_graphemes_and_multiline_paste() {
        let mut editor = Editor::default();
        editor.insert("one\r\n中👩‍💻e\u{301}");
        editor.key(KeyCode::Left.into());
        editor.key(KeyCode::Backspace.into());
        assert_eq!(editor.value, "one\n中e\u{301}");
        editor.key(KeyCode::Delete.into());
        assert_eq!(editor.value, "one\n中");
        editor.select(4, 7);
        editor.insert("文");
        assert_eq!(editor.value, "one\n文");
        assert_eq!(editor.layout(3), 2);
    }
}
