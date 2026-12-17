use super::theme::{BG, GOLD, MINT, MUTED, SKY};
use agent::tree::{Node, Phase};
use chrono::Utc;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::f32::consts::TAU;

pub(super) struct Activity {
    label: &'static str,
    accent: Color,
    started_at: i64,
}

impl Activity {
    pub(super) fn of(node: &Node) -> Option<Self> {
        let (label, accent) = match node.phase() {
            Phase::Running => ("Running", MINT),
            Phase::Awaiting => ("Waiting", SKY),
            Phase::Suspended => ("Approval", GOLD),
            Phase::Idle | Phase::Done | Phase::Aborted => return None,
        };
        Some(Self {
            label,
            accent,
            started_at: node.current_turn().first()?.at,
        })
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect) {
        let now = Utc::now().timestamp_millis();
        self.paint(
            frame,
            area,
            now.saturating_sub(self.started_at).max(0) as u64,
        );
    }

    fn paint(&self, frame: &mut Frame, area: Rect, millis: u64) {
        let seconds = millis / 1000;
        let room = usize::from(area.width).saturating_sub(2 + self.label.len() + 3);
        let time = match seconds {
            0..60 => format!("{seconds}s"),
            60..3600 if room >= 7 => format!("{}m {:02}s", seconds / 60, seconds % 60),
            60..3600 => format!("{}m", seconds / 60),
            _ if room >= 11 => format!(
                "{}h {:02}m {:02}s",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            ),
            _ if room >= 7 => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
            _ => format!("{}h", seconds / 3600),
        };
        let text = format!("{} ({time})", self.label);
        let cycle = (millis % 2400) as f32 / 2400.0;
        let pulse = 0.68 + 0.32 * (TAU * cycle).cos();
        let buffer = frame.buffer_mut();
        buffer[(area.x, area.y)]
            .set_char('✦')
            .set_fg(mix(BG, self.accent, pulse));

        // Start and finish outside the label so the sweep loops without a flash.
        const RADIUS: f32 = 4.0;
        let center = cycle * (text.len() as f32 - 1.0 + 2.0 * RADIUS) - RADIUS;
        for (x, ch) in (area.x + 2..area.right()).zip(text.chars()) {
            let distance = (f32::from(x - area.x - 2) - center).abs();
            let glow = (1.0 - distance / RADIUS).max(0.0);
            buffer[(x, area.y)]
                .set_char(ch)
                .set_bg(mix(BG, self.accent, glow * 0.33))
                .set_fg(mix(MUTED, Color::Rgb(248, 255, 255), glow));
        }
    }
}

fn mix(from: Color, to: Color, weight: f32) -> Color {
    let (Color::Rgb(r, g, b), Color::Rgb(red, green, blue)) = (from, to) else {
        return to;
    };
    let blend =
        |a: u8, b: u8| (f32::from(a) * (1.0 - weight) + f32::from(b) * weight).round() as u8;
    Color::Rgb(blend(r, red), blend(g, green), blend(b, blue))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    fn render(millis: u64, width: u16) -> Buffer {
        let activity = Activity {
            label: "Running",
            accent: MINT,
            started_at: 0,
        };
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| activity.paint(frame, frame.area(), millis))
            .unwrap()
            .buffer
            .clone()
    }

    #[test]
    fn icon_pulses_while_the_light_moves_across_the_label_and_time() {
        let start = render(0, 32);
        let left = render(600, 32);
        let right = render(1800, 32);
        assert_ne!(start[(0, 0)].fg, render(1200, 32)[(0, 0)].fg);
        assert_eq!(start[(0, 0)].fg, render(2400, 32)[(0, 0)].fg);
        for (lit, dim, x) in [(&left, &right, 3), (&right, &left, 12)] {
            assert_ne!(lit[(x, 0)].fg, MUTED);
            assert_ne!(lit[(x, 0)].bg, BG);
            assert_eq!(dim[(x, 0)].fg, MUTED);
            assert_eq!(dim[(x, 0)].bg, BG);
        }
    }

    #[test]
    fn elapsed_time_fits_the_available_space() {
        for (millis, width, expected) in [
            (130_000, 32, "✦ Running (2m 10s)"),
            (130_000, 17, "✦ Running (2m)"),
            (3_730_000, 32, "✦ Running (1h 02m 10s)"),
        ] {
            let frame = render(millis, width);
            let text: String = frame.content.iter().map(|cell| cell.symbol()).collect();
            assert_eq!(text.trim_end(), expected);
        }
    }
}
