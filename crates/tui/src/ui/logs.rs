use super::text::Document;
use super::theme::{GOLD, IRIS, MINT, MUTED, RED, SKY, TEXT, fg};
use super::transcript::Pane;
use crate::logging::{Entry, History};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use std::collections::VecDeque;
use tracing::Level;

fn color(level: Level) -> Color {
    match level {
        Level::ERROR => RED,
        Level::WARN => GOLD,
        Level::INFO => MINT,
        Level::DEBUG => SKY,
        Level::TRACE => IRIS,
    }
}

#[derive(Default)]
pub struct LogView {
    shown: History,
    rows: VecDeque<usize>,
}

impl LogView {
    pub fn title(&self, history: &History, pane: &Pane) -> String {
        let state = if pane.scroll.follow && pane.selection.is_none() {
            history.entries.len().to_string()
        } else {
            format!("Paused +{}", history.total.saturating_sub(self.shown.total))
        };
        let removed = history.total.saturating_sub(history.entries.len() as u64);
        let suffix = if removed == 0 {
            String::new()
        } else {
            format!(" · {removed} evicted")
        };
        format!("Logs · {} · {state}{suffix}", history.level)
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
        let retained = self.shown.entries.len().saturating_sub(added);
        if reflow || retained == 0 {
            pane.doc = Document::new(width);
            self.rows.clear();
        } else {
            let expired = self.rows.len() - retained;
            pane.doc.remove_first_rows(self.rows.drain(..expired).sum());
        }
        if self.shown.entries.is_empty() {
            pane.doc.raw("No logs yet", fg(MUTED));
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
