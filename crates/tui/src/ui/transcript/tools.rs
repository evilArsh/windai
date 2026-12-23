use super::{Transcript, pretty};
use crate::backend::{Stream, View};
use crate::ui::activity::mix;
use crate::ui::layout::fit;
use crate::ui::text::{Document, clean};
use crate::ui::theme::{SECONDARY_BG, SECONDARY_TEXT, SECONDARY_TITLE, TEXT, fg};
use crate::ui::tool_name;
use agent::context::{Context, Contexts, StopReason};
use agent::tree::{Node, Phase};
use ai::Content;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

// Message index and part index within that message
type Part = (usize, usize);

#[derive(Default)]
pub(super) struct Tools {
    items: BTreeMap<Part, Card>,
    live: BTreeMap<usize, Card>,
    opened: Option<Instant>,
    animated: bool,
}

#[derive(Default)]
struct Card {
    id: String,
    result: Option<Part>,
    expanded: bool,
    offset: usize,
    rows: usize,
    title: String,
    title_columns: Range<usize>,
    active: bool,
    approval: bool,
    rerender: bool,
}

fn content(entries: &[Context], (entry, part): Part) -> &Content {
    &entries[entry].message_data().unwrap().content[part]
}

// Tool nodes receive their own Tool input and return an Assistant reply
fn tool_input(entries: &[Context], index: usize, id: &str) -> Option<Part> {
    let previous = index.checked_sub(1)?;
    let input = &entries[previous];
    let reply = &entries[index];
    let message = input.message_data()?;
    if input.node != reply.node
        || input.turn_id != reply.turn_id
        || !message.role.is_tool()
        || !reply.message_data()?.role.is_assistant()
    {
        return None;
    }
    match message.content.as_slice() {
        [Content::ToolCallReq { call_id, .. }] if call_id == id && !id.is_empty() => {
            Some((previous, 0))
        }
        _ => None,
    }
}

fn preview(text: &str, width: usize, tail: bool) -> String {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let (line, more) = if tail {
        (lines.next_back(), lines.next_back().is_some())
    } else {
        (lines.next(), lines.next().is_some())
    };
    let line = line.unwrap_or("(empty)");
    if more && width > 1 {
        let shortened = fit(line, width - 1);
        if shortened.ends_with('…') {
            shortened
        } else {
            format!("{shortened}…")
        }
    } else {
        fit(line, width)
    }
}

pub(super) fn detail(doc: &mut Document, label: &str, text: &str) {
    let prefix = if doc.width() < 32 {
        if !label.is_empty() {
            doc.push(Span::styled(
                format!("  {label}"),
                fg(SECONDARY_TEXT).bold(),
            ));
        }
        Span::raw("  ")
    } else {
        Span::styled(format!("  {label:<4}  "), fg(SECONDARY_TEXT).bold())
    };
    doc.prefixed(prefix, text, fg(SECONDARY_TEXT));
}

impl Card {
    fn render(
        &mut self,
        doc: &mut Document,
        part: &Content,
        entries: &[Context],
        running: bool,
        stream: Option<&Stream>,
    ) {
        let (name, args) = match part {
            Content::ToolCallReq {
                call_name,
                call_arguments,
                ..
            } => (tool_name(call_name), call_arguments.as_deref()),
            _ => ("Unmatched output".into(), None),
        };
        let result = self.result.and_then(|key| match content(entries, key) {
            Content::ToolCallRes { content, .. } => Some(content),
            _ => None,
        });
        let reason = self
            .result
            .and_then(|(entry, _)| entries[entry].stop_reason());
        self.active = result.is_none() && running;
        self.title = clean(&name).replace('\n', " ");
        let output = result.map(|value| match value {
            serde_json::Value::String(s) => std::borrow::Cow::Borrowed(s.as_str()),
            _ if self.expanded => pretty(value),
            _ => std::borrow::Cow::Owned(value.to_string()),
        });
        let text = output
            .as_deref()
            .or_else(|| {
                stream.and_then(|s| {
                    if s.output.is_empty() {
                        s.progress.as_deref()
                    } else {
                        Some(&s.output)
                    }
                })
            })
            .unwrap_or(if self.approval {
                "Awaiting approval…"
            } else if self.active {
                "Waiting for output…"
            } else {
                "No matching output"
            });
        let truncated = stream.is_some_and(|s| s.truncated);
        let start = doc.len();
        let padding = doc.block_padding();
        doc.block(SECONDARY_BG, |doc| {
            self.header(doc, padding, reason);
            if self.expanded {
                if let Some(args) = args.filter(|s| !s.trim().is_empty()) {
                    detail(doc, "Args", args);
                }
                if truncated {
                    detail(doc, "", "Earlier output removed · last 64 KiB");
                }
                detail(doc, "Out", text);
                if let Some(s) = stream
                    && !s.output.is_empty()
                    && let Some(progress) = &s.progress
                {
                    detail(doc, "", progress);
                }
            } else {
                let prefix = if truncated { "… " } else { "  " };
                let line = preview(
                    text,
                    doc.width().saturating_sub(prefix.width()),
                    self.active,
                );
                doc.push(Line::styled(
                    fit(&format!("{prefix}{line}"), doc.width()),
                    fg(SECONDARY_TEXT),
                ));
            }
        });
        self.rows = doc.len() - start;
        self.rerender = false;
    }

    fn header(&mut self, doc: &mut Document, padding: usize, reason: Option<StopReason>) {
        let marker = if self.expanded { "▾ " } else { "▸ " };
        let columns = doc.width().saturating_sub(marker.width());
        let status = match reason {
            Some(StopReason::Failed) => "  Failed",
            Some(StopReason::Denied) => "  Denied",
            Some(StopReason::Aborted) => "  Stopped",
            _ => "",
        };
        let status = if !status.is_empty() && columns < status.width() + self.title.width() {
            " !"
        } else {
            status
        };
        let left = padding + marker.width();
        self.title_columns = left..left + columns.saturating_sub(status.width());
        let name = if self.expanded {
            self.title.clone()
        } else {
            fit(&self.title, self.title_columns.len())
        };
        doc.push(Line::from(vec![
            Span::styled(marker, fg(SECONDARY_TEXT)),
            Span::styled(name, fg(SECONDARY_TITLE).bold()),
            Span::styled(status, fg(SECONDARY_TEXT)),
        ]));
    }

    fn paint(&self, frame: &mut Frame, area: Rect, millis: usize) -> bool {
        let width = self.title_columns.len();
        if width == 0 || self.title_columns.end > usize::from(area.width) {
            return false;
        }
        let area = Rect::new(
            area.x + self.title_columns.start as u16,
            area.y,
            width as u16,
            1,
        );
        let overflow = !self.expanded && self.title.width() > width;
        if overflow && millis >= 1000 {
            let cycle = format!("{}    ", self.title);
            let count = cycle.graphemes(true).count();
            let step = ((millis - 1000) / 180) % (count + 6);
            let tail = cycle
                .graphemes(true)
                .cycle()
                .skip(step.min(count))
                .take(count)
                .collect::<String>();
            for x in area.x..area.right() {
                frame.buffer_mut()[(x, area.y)].set_char(' ');
            }
            frame.render_widget(
                Line::styled(fit(&tail, width), fg(SECONDARY_TITLE).bold()),
                area,
            );
        }
        if self.active && !self.approval {
            let end = width.min(self.title.width());
            let center = ((millis % 1800) * (end + 8)) as isize / 1800 - 4;
            for x in 0..end {
                let glow = (1.0 - center.abs_diff(x as isize) as f32 / 4.0).max(0.0);
                frame.buffer_mut()[(area.x + x as u16, area.y)].set_fg(mix(
                    SECONDARY_TITLE,
                    TEXT,
                    glow,
                ));
            }
        }
        (self.active && !self.approval) || overflow
    }
}

impl Tools {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.live.is_empty()
    }

    pub fn has_running_call(&self) -> bool {
        self.items.values().any(|c| c.active)
    }

    pub fn index(&mut self, contexts: &Contexts, previous: usize) {
        // Revisit only the last open batch when results arrive after their request
        let mut base = contexts.len();
        let mut batches = Vec::new();
        for batch in contexts.batches().rev() {
            if base <= previous {
                break;
            }
            base -= batch.len();
            batches.push((base, batch));
        }
        for (base, batch) in batches.into_iter().rev() {
            let mut calls = HashMap::new();
            for (i, entry) in batch.iter().enumerate() {
                let Some(msg) = entry.message_data() else {
                    continue;
                };
                if msg.role.is_system() {
                    continue;
                }
                for (j, part) in msg.content.iter().enumerate() {
                    let key = (base + i, j);
                    let (id, result) = match part {
                        Content::ToolCallReq { call_id, .. } => {
                            if i == 0
                                && !call_id.is_empty()
                                && (msg.role.is_assistant() || msg.role.is_tool())
                            {
                                calls
                                    .entry(call_id)
                                    .and_modify(|slot| *slot = None)
                                    .or_insert(Some(key));
                            }
                            (call_id, None)
                        }
                        Content::ToolCallRes { call_id, .. } => {
                            let request = if i != 0 {
                                calls.remove(call_id).flatten()
                            } else {
                                tool_input(contexts.entries(), base, call_id)
                            };
                            if let Some(request) = request
                                && let Some(item) = self.items.get_mut(&request)
                                && item.result.is_none_or(|r| r == key)
                            {
                                item.result = Some(key);
                                item.rerender |= key.0 >= previous;
                                continue;
                            }
                            (call_id, Some(key))
                        }
                        _ => continue,
                    };
                    if key.0 < previous {
                        continue;
                    }
                    let mut card = (key.0 == previous)
                        .then(|| self.live.remove(&j))
                        .flatten()
                        .filter(|card| card.id == *id)
                        .unwrap_or_default();
                    card.id.clone_from(id);
                    card.result = result;
                    self.items.insert(key, card);
                }
            }
        }
        self.live.clear();
    }

    pub fn render(&mut self, doc: &mut Document, start: usize, entries: &[Context], key: Part) {
        if let Some(card) = self.items.get_mut(&key) {
            card.offset = doc.len() - start;
            card.approval = false;
            card.render(doc, content(entries, key), entries, false, None);
        }
    }

    pub fn begin_tail(&mut self, stream: Option<&Stream>) {
        self.live.retain(|&id, _| {
            stream.is_some_and(|s| {
                s.blocks
                    .get(&(id as i64))
                    .is_some_and(|b| matches!(b.content, Content::ToolCallReq { .. }))
            })
        });
    }

    pub fn render_live(&mut self, doc: &mut Document, index: usize, part: &Content, offset: usize) {
        let Content::ToolCallReq { call_id, .. } = part else {
            return;
        };
        let card = self.live.entry(index).or_default();
        card.id.clone_from(call_id);
        card.offset = offset;
        card.render(doc, part, &[], true, None);
    }
}

impl Transcript {
    pub fn toggle_tool_at(&mut self, row: usize) -> bool {
        let target = self
            .tools
            .items
            .iter_mut()
            .filter_map(|(&(i, _), card)| Some((self.context_rows.get(i)?.start, card)))
            .chain(
                self.tools
                    .live
                    .values_mut()
                    .map(|card| (self.live_start.unwrap_or_default(), card)),
            )
            .find(|(start, card)| {
                let header = start + card.offset + 1;
                row == header || (!card.expanded && row == header + 1)
            });
        let Some((start, card)) = target else {
            return false;
        };
        card.expanded = !card.expanded;
        card.rerender = true;
        self.dirty = true;
        self.pane.selection = None;
        let scroll = &mut self.pane.scroll;
        scroll.top = scroll.top.min(start + card.offset);
        scroll.follow = false;
        true
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.pane.draw(frame, area);
        self.tools.animated = false;
        if self.pane.selection.is_some() || area.width < 2 {
            return;
        }
        let elapsed = self
            .tools
            .opened
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_millis() as usize;
        let scroll = &self.pane.scroll;
        let first = self.context_rows.partition_point(|r| r.end <= scroll.top);
        let history = self
            .tools
            .items
            .range((first, 0)..)
            .map(|(&(i, _), card)| (self.context_rows[i].start, card));
        let live = self
            .tools
            .live
            .values()
            .map(|card| (self.live_start.unwrap_or_default(), card));
        for (start, card) in history.chain(live) {
            let row = start + card.offset + 1;
            if row >= scroll.top + scroll.height {
                break;
            }
            if row >= scroll.top {
                let line = Rect::new(
                    area.x,
                    area.y + (row - scroll.top) as u16,
                    area.width - 1,
                    1,
                );
                self.tools.animated |= card.paint(frame, line, elapsed);
            }
        }
    }

    pub fn animated(&self) -> bool {
        self.tools.animated
    }

    pub(super) fn refresh_tools(&mut self, node: &Node, view: &View) {
        let entries = self.contexts.entries();
        let pending = self
            .tools
            .items
            .iter()
            .filter_map(|(&key, card)| (card.rerender || card.result.is_none()).then_some(key))
            .collect::<Vec<_>>();
        for key in pending {
            let (i, _) = key;
            let entry = &entries[i];
            let card = self.tools.items.get_mut(&key).unwrap();
            let running = card.result.is_none()
                && entry.node == node.id()
                && entry.turn_id == *node.turn_id()
                && matches!(node.phase(), Phase::Awaiting | Phase::Running)
                && entries[i + 1..]
                    .iter()
                    .all(|e| e.message_data().is_some_and(|m| m.role.is_tool()));
            let source = if !running {
                None
            } else if entry.message_data().is_some_and(|m| m.role.is_tool()) {
                Some(node)
            } else {
                node.children()
                    .iter()
                    .filter_map(|&id| view.node(id))
                    .find(|child| {
                        child.by_turn() == Some(&entry.turn_id)
                            && child.spawn().and_then(|s| s.call_id()) == Some(&card.id)
                            && matches!(child.phase(), Phase::Running | Phase::Suspended)
                    })
            };
            let approval = source.is_some_and(|s| s.phase().is_suspended());
            let live = source.and_then(|s| view.live.get(&s.id()));
            if !card.rerender
                && card.active == running
                && card.approval == approval
                && live.is_none()
            {
                continue;
            }
            card.approval = approval;
            let mut replacement = Document::new(self.pane.doc.width() as u16);
            let start = self.context_rows[i].start + card.offset;
            let end = start + card.rows;
            card.render(
                &mut replacement,
                content(entries, key),
                entries,
                running,
                live,
            );
            let diff = replacement.len() as isize - (end - start) as isize;
            let tail = self.pane.doc.text().len() - self.history_bytes;
            self.pane.doc.replace_rows(start..end, replacement);
            self.history_bytes = self.pane.doc.text().len() - tail;
            if diff != 0 {
                let offset = start - self.context_rows[i].start;
                self.headings.shift(i, offset, diff);
                for (_, next) in self.tools.items.range_mut((i, key.1 + 1)..=(i, usize::MAX)) {
                    next.offset = next.offset.saturating_add_signed(diff);
                }
                self.context_rows[i].end = self.context_rows[i].end.saturating_add_signed(diff);
                for range in &mut self.context_rows[i + 1..] {
                    *range = range.start.saturating_add_signed(diff)
                        ..range.end.saturating_add_signed(diff);
                }
                if self.live_start.is_some() {
                    self.live_start = Some(self.history_rows())
                }
                if self.pane.doc.len() <= self.pane.scroll.top + self.pane.scroll.height {
                    self.pane.scroll.follow = true
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn marquee_moves_whole_graphemes_and_keeps_the_disclosure_marker() {
        let mut card = Card::default();
        let mut doc = Document::new(15);
        let part = Content::new_tool_req("hidden", "中文工具目录名称", None::<String>);
        card.render(&mut doc, &part, &[], false, None);
        let mut terminal = Terminal::new(TestBackend::new(15, 1)).unwrap();
        for (millis, expected) in [(1000, "中"), (1180, "文"), (1360, "工")] {
            let frame = terminal
                .draw(|f| {
                    doc.draw(f, f.area(), 1, None);
                    assert!(card.paint(f, f.area(), millis));
                })
                .unwrap();
            assert_eq!(frame.buffer[(1, 0)].symbol(), "▸");
            assert_eq!(frame.buffer[(1, 0)].fg, SECONDARY_TEXT);
            assert_eq!(frame.buffer[(3, 0)].symbol(), expected);
            assert_eq!(frame.buffer[(3, 0)].fg, SECONDARY_TITLE);
            assert_eq!(frame.buffer[(3, 0)].bg, SECONDARY_BG);
        }
    }
}
