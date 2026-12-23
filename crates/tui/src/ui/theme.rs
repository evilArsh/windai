use super::REASONS;
use ratatui::style::{Color, Modifier, Style};
use tui_markdown::StyleSheet;

pub const BG: Color = Color::Rgb(14, 20, 30);
pub const PANEL: Color = Color::Rgb(20, 29, 42);
pub const SURFACE: Color = Color::Rgb(28, 40, 56);
pub const USER_BG: Color = Color::Rgb(32, 53, 74);
pub const SECONDARY_BG: Color = Color::Rgb(25, 27, 32);
pub const SECONDARY_TITLE: Color = Color::Rgb(172, 177, 186);
pub const SECONDARY_TEXT: Color = Color::Rgb(133, 140, 152);
pub const LINE: Color = Color::Rgb(57, 76, 96);
pub const TEXT: Color = Color::Rgb(222, 231, 241);
pub const MUTED: Color = Color::Rgb(145, 166, 189);
pub const MINT: Color = Color::Rgb(86, 218, 186);
pub const SKY: Color = Color::Rgb(119, 190, 250);
pub const IRIS: Color = Color::Rgb(183, 160, 251);
pub const GOLD: Color = Color::Rgb(250, 199, 123);
pub const ORANGE: Color = Color::Rgb(255, 151, 76);
pub const CORAL: Color = Color::Rgb(255, 103, 99);
pub const RED: Color = Color::Rgb(247, 135, 142);
pub const REASON_COLORS: [Color; REASONS.len()] = [MUTED, SKY, MINT, GOLD, ORANGE, CORAL];
pub const SELECTED: Style = Style::new()
    .fg(Color::Rgb(47, 84, 110))
    .bg(Color::White)
    .add_modifier(Modifier::REVERSED);

pub const fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

#[derive(Clone)]
pub struct Markdown;

impl StyleSheet for Markdown {
    fn heading(&self, level: u8) -> Style {
        fg(match level {
            1 => MINT,
            2 => SKY,
            _ => IRIS,
        })
        .bold()
    }

    fn heading_marker(&self, level: u8) -> &str {
        match level {
            1 => "◆",
            2 => "▸",
            _ => "·",
        }
    }

    fn code(&self) -> Style {
        fg(GOLD).bg(SURFACE)
    }

    fn link(&self) -> Style {
        fg(SKY).underlined()
    }

    fn blockquote(&self) -> Style {
        fg(MUTED).italic()
    }

    fn table_header(&self) -> Style {
        fg(SKY).bold()
    }

    fn table_border(&self) -> Style {
        fg(LINE)
    }

    fn list_marker(&self) -> Style {
        fg(MINT)
    }
}
