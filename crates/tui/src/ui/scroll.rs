use super::theme::{LINE, MINT, fg};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Span;
use std::ops::Range;

#[derive(Default)]
pub struct Scroll {
    pub top: usize,
    pub height: usize,
    pub follow: bool,
    total: usize,
}

impl Scroll {
    pub fn tail() -> Self {
        Self {
            follow: true,
            ..Self::default()
        }
    }

    pub fn update(&mut self, total: usize, height: u16) {
        self.total = total;
        self.height = height.into();
        self.top = if self.follow {
            self.max()
        } else {
            self.top.min(self.max())
        };
    }

    fn max(&self) -> usize {
        self.total.saturating_sub(self.height)
    }

    pub fn move_by(&mut self, steps: isize) {
        self.jump(self.top.saturating_add_signed(steps));
    }

    pub fn jump(&mut self, row: usize) {
        self.top = row.min(self.max());
        self.follow = self.top == self.max();
    }

    pub fn reveal(&mut self, row: usize) {
        self.top = self
            .top
            .min(row)
            .max((row + 1).saturating_sub(self.height))
            .min(self.max());
        self.follow = false;
    }

    fn thumb(&self) -> Option<Range<usize>> {
        if self.height == 0 || self.max() == 0 {
            return None;
        }
        let len = (self.height * self.height / self.total).max(1);
        let start = (self.top * (self.height - len) + self.max() / 2) / self.max();
        Some(start..start + len)
    }

    pub fn grab(&mut self, row: usize) -> Option<usize> {
        let thumb = self.thumb()?;
        if thumb.contains(&row) {
            return Some(row - thumb.start);
        }
        let grip = thumb.len() / 2;
        self.drag(row, grip);
        Some(grip)
    }

    pub fn drag(&mut self, row: usize, grip: usize) {
        if let Some(thumb) = self.thumb() {
            let travel = self.height - thumb.len();
            if travel > 0 {
                let start = row.saturating_sub(grip).min(travel);
                self.jump((start * self.max() + travel / 2) / travel);
            }
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let Some(thumb) = self.thumb() else { return };
        if area.is_empty() {
            return;
        }
        for (index, y) in (area.top()..area.bottom()).enumerate() {
            let symbol = if thumb.contains(&index) {
                Span::styled("┃", fg(MINT))
            } else {
                Span::styled("│", fg(LINE))
            };
            frame.render_widget(symbol, Rect::new(area.right() - 1, y, 1, 1));
        }
    }
}

#[derive(Default)]
pub struct List {
    pub scroll: Scroll,
    pub selected: usize,
}

impl List {
    pub fn update(&mut self, total: usize, height: u16) {
        self.scroll.update(total, height);
        let end = (self.scroll.top + self.scroll.height).min(total);
        self.selected = self
            .selected
            .min(end.saturating_sub(1))
            .max(self.scroll.top);
    }

    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.scroll.total.saturating_sub(1));
        self.scroll.reveal(self.selected);
    }

    pub fn step(&mut self, by: isize) {
        self.select(self.selected.saturating_add_signed(by));
    }

    pub fn hit(&self, y: u16) -> Option<usize> {
        let index = self.scroll.top + usize::from(y);
        (index < self.scroll.total).then_some(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_follows_the_tail_until_user_scrolls_up() {
        let mut s = Scroll::tail();
        s.update(100_500, 30);
        assert_eq!(s.top, 100_470);
        s.move_by(-3);
        s.update(100_520, 30);
        assert_eq!(s.top, 100_467);
        let grip = s.grab(0).unwrap();
        assert_eq!(s.top, 0);
        s.drag(29, grip);
        assert!(s.follow);
        assert_eq!(s.top, 100_490);
        s.update(3, 30);
        assert!(s.thumb().is_none());
        assert_eq!(s.top, 0);
    }
}
