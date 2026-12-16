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
    selected: Option<usize>,
}

impl<const N: usize> Buttons<N> {
    pub fn new(labels: [&'static str; N]) -> Self {
        Self {
            labels,
            areas: [Rect::ZERO; N],
            selected: None,
        }
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn key(&mut self, code: KeyCode) -> Option<usize> {
        if N == 0 {
            return None;
        }
        match code {
            KeyCode::Left | KeyCode::BackTab => {
                self.selected = Some(self.selected.map_or(0, |i| (i + N - 1) % N));
            }
            KeyCode::Right | KeyCode::Tab => {
                self.selected = Some(self.selected.map_or(1 % N, |i| (i + 1) % N));
            }
            KeyCode::Enter => return self.selected(),
            _ => (),
        }
        None
    }

    pub fn click(&mut self, pos: Position) -> bool {
        let Some(index) = self.areas.iter().position(|area| area.contains(pos)) else {
            return false;
        };
        self.selected = Some(index);
        true
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.areas.fill(Rect::ZERO);
        if N == 0 || area.is_empty() {
            return;
        }
        let gap = if usize::from(area.width) >= N * 12 {
            3
        } else {
            1
        };
        let space = gap * (N - 1);
        let natural = self.labels.iter().map(|s| s.width()).max().unwrap_or(0) + 4;
        let width = natural.min(usize::from(area.width).saturating_sub(space) / N);
        if width == 0 {
            return;
        }
        let mut x = area.x + (area.width - (N * width + space) as u16) / 2;
        for (i, label) in self.labels.iter().enumerate() {
            let style = if self.selected == Some(i) {
                fg(BG).bg(MINT).bold()
            } else {
                fg(TEXT).bg(SURFACE)
            };
            let rect = Rect::new(x, area.y, width as u16, 1);
            self.areas[i] = rect;
            frame.buffer_mut().set_style(rect, style);
            frame.render_widget(Line::styled(fit(label, width), style).centered(), rect);
            x = rect.right().saturating_add(gap as u16);
        }
    }
}
