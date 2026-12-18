use super::{TOOL_RESULT_ICON, Transcript, pretty, render_part};
use crate::ui::layout::fit;
use crate::ui::text::Document;
use crate::ui::theme::{MINT, MUTED, RED, TOOL_RESULT_BG, fg};
use crate::ui::tool_name;
use agent::context::{Context, StopReason};
use ai::{Content, Role};
use ratatui::text::{Line, Span};
use std::collections::{BTreeMap, HashMap};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Tools {
    requests: HashMap<String, String>,
    pub items: BTreeMap<usize, ToolItem>,
}

pub(super) struct ToolItem {
    number: usize,
    name: String,
    expanded: bool,
    aborted: bool,
}

impl ToolItem {
    fn header(&self, width: usize) -> Line<'static> {
        let marker = if self.expanded { "▾ " } else { "▸ " };
        let (icon, color) = match (self.aborted, width >= 32) {
            (true, true) => ("Stopped", RED),
            (true, false) => ("×", RED),
            (false, _) => (TOOL_RESULT_ICON, MINT),
        };
        let number = format!(" #{} ", self.number);
        let room = width.saturating_sub(marker.width() + icon.width() + number.width());
        Line::from(vec![
            Span::styled(marker, fg(color).bold()),
            Span::styled(icon, fg(color)),
            Span::styled(number, fg(MUTED)),
            Span::styled(fit(&self.name, room), fg(color)),
        ])
    }

    pub(super) fn render(&self, doc: &mut Document, context: &Context) {
        let start = doc.len();
        doc.push(self.header(doc.width()));
        if self.expanded
            && let Some(message) = context.message_data()
        {
            for part in &message.content {
                match part {
                    Content::ToolCallRes { content, .. } => doc.raw(&pretty(content), fg(MUTED)),
                    _ => render_part(doc, part, false),
                }
            }
        }
        doc.background(start, TOOL_RESULT_BG);
        if self.expanded {
            doc.push("");
        }
    }
}

impl Tools {
    pub fn append(&mut self, entries: &[Context], start: usize) {
        for (index, entry) in entries.iter().enumerate().skip(start) {
            let Some(message) = entry.message_data() else {
                continue;
            };
            match message.role {
                Role::User => self.requests.clear(),
                Role::Assistant => {
                    for part in &message.content {
                        if let Content::ToolCallReq {
                            call_id, call_name, ..
                        } = part
                        {
                            self.requests.insert(call_id.clone(), tool_name(call_name));
                        }
                    }
                }
                Role::Tool => {
                    let name = message
                        .content
                        .iter()
                        .find_map(|part| match part {
                            Content::ToolCallRes { call_id, .. } => Some(
                                self.requests
                                    .remove(call_id)
                                    .unwrap_or_else(|| call_id.clone()),
                            ),
                            _ => None,
                        })
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Tool".into());
                    self.items.insert(
                        index,
                        ToolItem {
                            number: self.items.len() + 1,
                            name,
                            expanded: false,
                            aborted: entry.stop_reason() == Some(StopReason::Aborted),
                        },
                    );
                }
                _ => (),
            }
        }
    }
}

impl Transcript {
    pub fn toggle_tool_at(&mut self, row: usize) -> bool {
        let Ok(index) = self
            .context_rows
            .binary_search_by_key(&row, |range| range.start)
        else {
            return false;
        };
        self.toggle_tool(index)
    }

    fn toggle_tool(&mut self, index: usize) -> bool {
        let Some(item) = self.tools.items.get_mut(&index) else {
            return false;
        };
        let row = self.context_rows[index].start;
        let scroll = &mut self.pane.scroll;
        if row < scroll.top || row + 1 >= scroll.top + scroll.height {
            scroll.top = row;
        }
        item.expanded = !item.expanded;
        let rows = &self.context_rows[index];
        let mut result = Document::new(self.pane.doc.width() as u16);
        item.render(&mut result, &self.contexts.entries()[index]);
        let tail_bytes = self.pane.doc.text().len() - self.history_bytes;
        let old_end = rows.end;
        let end = rows.start + result.len();
        self.pane.doc.replace_rows(rows.clone(), result);
        self.context_rows[index].end = end;
        for rows in &mut self.context_rows[index + 1..] {
            *rows = end + (rows.start - old_end)..end + (rows.end - old_end);
        }
        self.history_bytes = self.pane.doc.text().len() - tail_bytes;
        self.pane.selection = None;
        scroll.follow = scroll.top + scroll.height >= self.pane.doc.len();
        if self.live_start.is_some() {
            self.live_start = Some(self.history_rows());
        }
        true
    }
}
