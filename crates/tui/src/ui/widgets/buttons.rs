use crate::ui::layout::fit;
use crate::ui::theme::{BG, MINT, SURFACE, TEXT, fg};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

pub struct Buttons<const N: usize> {
    labels: [&'static str; N],
    areas: [Rect; N],
    selected: usize,
}

impl<const N: usize> Buttons<N> {
    pub fn new(labels: [&'static str; N], selected: usize) -> Self {
        Self {
            labels,
            areas: [Rect::ZERO; N],
            selected,
        }
    }

    pub fn key(&mut self, code: KeyCode) -> Option<usize> {
        if N == 0 {
            return None;
        }
        match code {
            KeyCode::Left => self.selected = self.selected.saturating_sub(1),
            KeyCode::Right => self.selected = (self.selected + 1).min(N - 1),
            KeyCode::BackTab => {
                self.selected = (self.selected + N - 1) % N;
            }
            KeyCode::Tab => {
                self.selected = (self.selected + 1) % N;
            }
            KeyCode::Enter => return Some(self.selected),
            _ => (),
        }
        None
    }

    pub fn click(&mut self, pos: Position) -> bool {
        let Some(index) = self.areas.iter().position(|area| area.contains(pos)) else {
            return false;
        };
        self.selected = index;
        true
    }

    fn label_width(&self) -> usize {
        self.labels.iter().map(|s| s.width()).max().unwrap_or(0)
    }

    pub fn rows(&self, width: u16) -> u16 {
        if usize::from(width) < self.label_width() * N + 3 * N.saturating_sub(1) {
            N as u16
        } else {
            1
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.areas.fill(Rect::ZERO);
        if N == 0 || area.is_empty() {
            return;
        }
        let columns = if usize::from(area.height) >= N { 1 } else { N };
        let gap = if usize::from(area.width) >= columns * 12 {
            3
        } else {
            1
        };
        let space = gap * (columns - 1);
        let natural = self.label_width() + 4;
        let width = natural.min(usize::from(area.width).saturating_sub(space) / columns);
        if width == 0 {
            return;
        }
        let left = area.x + (area.width - (columns * width + space) as u16) / 2;
        for (i, label) in self.labels.iter().enumerate() {
            let style = if self.selected == i {
                fg(BG).bg(MINT).bold()
            } else {
                fg(TEXT).bg(SURFACE)
            };
            let x = left + ((i % columns) * (width + gap)) as u16;
            let y = area.y + (i / columns) as u16;
            let rect = Rect::new(x, y, width as u16, 1);
            self.areas[i] = rect;
            frame.buffer_mut().set_style(rect, style);
            frame.render_widget(Line::styled(fit(label, width), style).centered(), rect);
        }
    }
}
