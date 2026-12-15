use super::layout::fit;
use super::text::Document;
use super::theme::{BG, GOLD, IRIS, MINT, MUTED, PANEL, RED, SKY, SURFACE, TEXT, fg};
use super::transcript::Pane;
use crate::logging::{Entry, History};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use std::collections::VecDeque;
use tracing::Level;
use tracing::level_filters::LevelFilter;

fn color(level: Level) -> Color {
    match level {
        Level::ERROR => RED,
        Level::WARN => GOLD,
        Level::INFO => MINT,
        Level::DEBUG => SKY,
        Level::TRACE => IRIS,
    }
}

pub fn bar(frame: &mut Frame, area: Rect, history: &History) {
    if area.is_empty() {
        return;
    }
    let mut line = Line::from(vec![
        Span::styled(" /logs ", fg(SKY).bg(SURFACE).bold()),
        Span::styled(format!(" {}  ", history.level), fg(MUTED)),
    ]);
    if history.level == LevelFilter::OFF {
        line.push_span(Span::styled("已停止接收 · /loglevel 调整", fg(GOLD)));
    } else if let Some(entry) = history.entries.back() {
        let accent = color(entry.level);
        line.push_span(Span::styled(
            format!(" {} ", entry.level),
            fg(BG).bg(accent).bold(),
        ));
        if area.width >= 84 {
            line.push_span(Span::styled(
                format!("  {} ", entry.time.format("%H:%M:%S")),
                fg(MUTED),
            ));
        }
        let room = usize::from(area.width).saturating_sub(line.width() + 2);
        let first = entry.message.lines().next().unwrap_or(&entry.target);
        line.push_span(Span::styled(format!(" {}", fit(first, room)), fg(TEXT)));
    } else {
        line.push_span(Span::styled("等待运行日志", fg(MUTED)));
    }
    frame.render_widget(line.style(fg(TEXT).bg(PANEL)), area);
}

#[derive(Default)]
pub struct LogView {
    shown: History,
    rows: VecDeque<usize>,
}

impl LogView {
    pub fn title(&self, history: &History, pane: &Pane) -> String {
        let state = if pane.scroll.follow && pane.selection.is_none() {
            format!("{} 条", history.entries.len())
        } else {
            format!("暂停  +{}", history.total.saturating_sub(self.shown.total))
        };
        format!("运行日志  ·  {}  ·  {state}", history.level)
    }

    pub fn sync(&mut self, pane: &mut Pane, width: u16, history: &History) {
        let reflow = pane.doc.width() != usize::from(width);
        let live = pane.scroll.follow && pane.selection.is_none();
        if !reflow && (!live || self.shown.total == history.total) {
            return;
        }
        let top = (reflow && !live).then(|| pane.doc.hit(pane.scroll.top, 0).start);
        let added = history.total.saturating_sub(self.shown.total) as usize;
        if live {
            self.shown.clone_from(history);
        }
        // Keep the reader's snapshot intact until they return to the tail
        let retained = self.shown.entries.len().saturating_sub(added);
        if reflow || retained == 0 {
            pane.doc = Document::new(width);
            self.rows.clear();
        } else {
            let expired = self.rows.len() - retained;
            pane.doc.remove_first_rows(self.rows.drain(..expired).sum());
        }
        if self.shown.entries.is_empty() {
            pane.doc.raw("暂无运行日志", fg(MUTED));
        }
        for entry in self.shown.entries.iter().skip(self.rows.len()) {
            let start = pane.doc.len();
            render(&mut pane.doc, entry);
            self.rows.push_back(pane.doc.len() - start);
        }
        if let Some(byte) = top {
            pane.scroll.top = pane.doc.position(byte).0;
        }
    }
}

fn render(doc: &mut Document, entry: &Entry) {
    doc.push(Line::from(vec![
        Span::styled(entry.time.format("%H:%M:%S%.3f").to_string(), fg(MUTED)),
        Span::styled(
            format!("  {:<5}  ", entry.level),
            fg(color(entry.level)).bold(),
        ),
        Span::styled(&entry.target, fg(SKY)),
    ]));
    doc.raw(&entry.message, fg(TEXT));
}
