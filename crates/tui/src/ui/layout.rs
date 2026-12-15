use ratatui::layout::{Margin, Rect};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Focus {
    #[default]
    Input,
    Main,
    Layer(usize),
}

#[derive(Default)]
pub struct Screen {
    pub header: Rect,
    pub main: Rect,
    pub input_box: Rect,
    pub input: Rect,
    pub logs: Rect,
    pub sidebar: Rect,
    pub menu: Rect,
}

impl Screen {
    const SPLIT_WIDTH: u16 = 68;

    pub fn compact(&self) -> bool {
        (1..Self::SPLIT_WIDTH).contains(&(self.header.width + self.sidebar.width))
    }

    pub fn split(mut area: Rect, focus: Focus, hidden: bool) -> (Rect, Rect, Rect) {
        let log_height = u16::from(area.height >= 10);
        area.height -= log_height;
        let logs = Rect::new(area.x, area.bottom(), area.width, log_height);
        let width = if area.width >= Self::SPLIT_WIDTH {
            if hidden {
                0
            } else {
                (area.width / 3).clamp(29, 46)
            }
        } else if matches!(focus, Focus::Layer(_)) {
            area.width
        } else {
            0
        };
        let left = Rect {
            width: area.width - width,
            ..area
        };
        (
            left,
            Rect::new(left.right(), area.y, width, area.height),
            logs,
        )
    }

    pub fn new(left: Rect, sidebar: Rect, logs: Rect, rows: usize, commands: usize) -> Self {
        let header = Rect {
            height: left.height.min(1),
            ..left
        };
        let reserved = if commands > 0 { 3 } else { 2 };
        let height = (rows.clamp(1, 6) as u16 + 2).min(left.height.saturating_sub(reserved));
        let input_box = Rect::new(
            left.x,
            left.bottom().saturating_sub(height),
            left.width,
            height,
        );
        let input = Rect::new(
            left.x.saturating_add(3),
            input_box.y.saturating_add(1),
            left.width.saturating_sub(4),
            height.saturating_sub(2),
        );
        let main = Rect::new(
            left.x.saturating_add(2),
            header.bottom().saturating_add(1),
            left.width.saturating_sub(3),
            input_box.y.saturating_sub(header.bottom() + 1),
        );
        let menu_height = if commands == 0 {
            0
        } else {
            (commands as u16 + 2)
                .min((left.height / 2).clamp(6, 14))
                .min(input_box.y.saturating_sub(left.y))
        };
        let menu = Rect::new(
            left.x,
            input_box.y.saturating_sub(menu_height),
            left.width,
            menu_height,
        );
        Self {
            header,
            main,
            input_box,
            input,
            logs,
            sidebar,
            menu,
        }
    }
}

pub fn inset(area: Rect, x: u16, y: u16) -> Rect {
    area.inner(Margin::new(x, y))
}

pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

pub fn fit(text: &str, width: usize) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.width() <= width {
        return text;
    }
    if width == 0 {
        return String::new();
    }
    let mut left = width - 1;
    let mut result = String::new();
    for unit in text.graphemes(true) {
        if unit.width() > left {
            break;
        }
        result.push_str(unit);
        left -= unit.width();
    }
    result.push('…');
    result
}

pub fn session_label(id: &str) -> String {
    let suffix = id
        .splitn(3, '-')
        .nth(2)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    fit(suffix, 8)
}

pub struct Stack {
    weights: Vec<f64>,
    pub panels: Vec<Rect>,
    pub dividers: Vec<Rect>,
}

impl Stack {
    pub fn new(layers: usize) -> Self {
        Self {
            weights: vec![1.0; layers],
            panels: vec![Rect::ZERO; layers],
            dividers: vec![Rect::ZERO; layers.saturating_sub(1)],
        }
    }

    pub fn split(&mut self, area: Rect) {
        let mut remaining = area.height.saturating_sub(self.dividers.len() as u16);
        let mut weight: f64 = self.weights.iter().sum();
        let mut y = area.top();
        let count = self.panels.len();
        let min = (usize::from(remaining) / count.max(1)).min(4) as u16;
        for (i, panel) in self.panels.iter_mut().enumerate() {
            let max = remaining.saturating_sub((count - i - 1) as u16 * min);
            let height =
                ((f64::from(remaining) * self.weights[i] / weight).round() as u16).clamp(min, max);
            *panel = Rect::new(area.x, y, area.width, height);
            remaining -= height;
            weight -= self.weights[i];
            y += height;
            if let Some(divider) = self.dividers.get_mut(i) {
                *divider = Rect::new(area.x, y, area.width, u16::from(y < area.bottom()));
                y = divider.bottom();
            }
        }
    }

    pub fn drag(&mut self, index: usize, y: u16) {
        let a = self.panels[index];
        let b = self.panels[index + 1];
        let total = a.height + b.height;
        if total <= 8 {
            return;
        }
        let first = y.saturating_sub(a.y).clamp(4, total - 4);
        let weight = self.weights[index] + self.weights[index + 1];
        self.weights[index] = weight * f64::from(first) / f64::from(total);
        self.weights[index + 1] = weight - self.weights[index];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_only_changes_adjacent_panels_and_scales_on_resize() {
        let mut split = Stack::new(3);
        let area = Rect::new(10, 0, 35, 32);
        split.split(area);
        assert!(split.panels.iter().all(|p| p.height == 10));
        split.drag(0, 3);
        split.split(area);
        assert_eq!(
            split.panels.iter().map(|p| p.height).collect::<Vec<_>>(),
            [4, 16, 10]
        );
        split.split(Rect { height: 62, ..area });
        assert_eq!(split.panels[0].height, 8);
        assert_eq!(split.panels[2].height, 20);
        split.split(Rect::ZERO);
    }
}
