use super::{Transcript, pretty, render_part};
use crate::ui::layout::fit;
use crate::ui::text::Document;
use crate::ui::theme::{IRIS, MUTED, RED, SKY, fg};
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

#[derive(Clone)]
pub struct ToolItem {
    pub id: String,
    number: usize,
    name: String,
    expanded: bool,
    aborted: bool,
}

impl ToolItem {
    pub fn header(&self, width: usize) -> Line<'static> {
        let (marker, action) = if self.expanded {
            ("▾ ", " 收起")
        } else {
            ("▸ ", " 展开")
        };
        let label = match (self.aborted, width >= 32) {
            (true, true) => "已中止 ",
            (true, false) => "×",
            (false, true) => "结果 ",
            (false, false) => "",
        };
        let number = format!("#{} ", self.number);
        let room =
            width.saturating_sub(marker.width() + action.width() + label.width() + number.width());
        Line::from(vec![
            Span::styled(marker, fg(IRIS).bold()),
            Span::styled(label, fg(if self.aborted { RED } else { MUTED })),
            Span::styled(number, fg(MUTED)),
            Span::styled(fit(&self.name, room), fg(IRIS)),
            Span::styled(action, fg(SKY)),
        ])
    }

    pub(super) fn render(&self, doc: &mut Document, context: &Context) {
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
                            self.requests.insert(call_id.clone(), call_name.clone());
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
                        .unwrap_or_else(|| "工具".into());
                    self.items.insert(
                        index,
                        ToolItem {
                            id: entry.id.clone(),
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
    pub fn tool_items(&self) -> Vec<ToolItem> {
        self.tools.items.values().rev().cloned().collect()
    }

    pub fn toggle_tool_at(&mut self, row: usize) -> bool {
        let Ok(index) = self
            .context_rows
            .binary_search_by_key(&row, |range| range.start)
        else {
            return false;
        };
        self.toggle_tool(index)
    }

    pub fn toggle_tool_id(&mut self, id: &str) {
        if let Some((&index, _)) = self.tools.items.iter().find(|(_, item)| item.id == id) {
            self.toggle_tool(index);
        }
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
