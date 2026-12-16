mod reasoning;
mod tools;

use super::arguments::display_arguments;
use super::scroll::Scroll;
#[cfg(test)]
use super::tests::MARKDOWN_PARSES;
use super::text::{Document, clean};
use super::theme::{GOLD, IRIS, MINT, MUTED, Markdown, RED, SKY, TEXT, USER_BG, fg};
use crate::backend::Stream;
use agent::block::Block;
use agent::context::{Context, Contexts, Kind, StopReason};
use agent::tree::{Node, NodeId};
use ai::{Content, Role};
use chrono::{DateTime, Local};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use reasoning::Headings;
pub use reasoning::Reasoning;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::mem;
use std::ops::Range;
use std::sync::Arc;
pub use tools::ToolItem;
use tools::Tools;
use tui_markdown::{Options, from_str_with_options};

#[derive(Clone, Copy)]
pub struct DisplayOptions<'a> {
    pub details: bool,
    pub reasoning: &'a Reasoning,
}

#[derive(Default)]
pub struct Pane {
    pub doc: Document,
    pub scroll: Scroll,
    pub selection: Option<Range<usize>>,
}

impl Pane {
    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.scroll.update(self.doc.len(), area.height);
        let body = Rect {
            width: area.width.saturating_sub(1),
            ..area
        };
        self.doc
            .draw(frame, body, self.scroll.top, self.selection.clone());
        if area.x > 0 && !area.is_empty() {
            for (index, y) in (self.scroll.top..).zip(area.top()..area.bottom()) {
                if self.doc.background_at(index) == Some(USER_BG) {
                    frame.buffer_mut()[(area.x - 1, y)]
                        .set_symbol("▎")
                        .set_fg(MINT);
                }
            }
        }
        self.scroll.draw(frame, area);
    }

    pub fn selected(&self) -> Option<&str> {
        self.doc
            .text()
            .get(self.selection.clone()?)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Default)]
pub struct Transcript {
    pub pane: Pane,
    node: Option<NodeId>,
    contexts: Arc<Contexts>,
    context_rows: Vec<Range<usize>>,
    history_bytes: usize,
    tools: Tools,
    headings: Headings,
    full_results: bool,
    live: HashMap<i64, LiveBlock>,
    live_start: Option<usize>,
    details: bool,
    pub dirty: bool,
}

impl Transcript {
    pub fn for_popup() -> Self {
        Self {
            full_results: true,
            ..Self::default()
        }
    }

    pub fn sync(
        &mut self,
        area: Rect,
        node: &Node,
        stream: Option<&Stream>,
        options: DisplayOptions<'_>,
    ) {
        let DisplayOptions { details, reasoning } = options;
        let toggled = self.headings.revision != reasoning.revision;
        let width = area.width.saturating_sub(1).max(1);
        let switched = self.node != Some(node.id());
        let reflow = self.pane.doc.width() != usize::from(width);
        if !self.dirty && !switched && !reflow && self.details == details && !toggled {
            return;
        }
        let contexts = node.share_contexts();
        let entries = contexts.entries();
        let stream = stream.filter(|_| !node.phase().is_suspended());
        let same_history = Arc::ptr_eq(&self.contexts, &contexts);
        let changed = !same_history
            && (entries.len() < self.context_rows.len()
                || self
                    .contexts
                    .entries()
                    .iter()
                    .zip(entries)
                    .any(|(old, new)| old.id != new.id));
        let rebuild = switched || reflow || self.details != details || changed || toggled;
        let continued = !rebuild
            && entries.len() == self.context_rows.len()
            && stream.is_some()
            && self.live_start.is_some();
        if continued
            && same_history
            && !self.pane.scroll.follow
            && self.pane.scroll.top + usize::from(area.height) <= self.history_rows()
            && self
                .pane
                .selection
                .as_ref()
                .is_none_or(|r| r.end <= self.history_bytes)
        {
            return;
        }
        let saved = (!switched && !changed)
            .then(|| self.pane.selection.clone())
            .flatten()
            .filter(|r| rebuild || r.end > self.history_bytes)
            .and_then(|r| Some((r.start, self.pane.selected()?.to_owned())));
        let top = (reflow && !switched && !self.pane.scroll.follow)
            .then(|| self.pane.doc.hit(self.pane.scroll.top, 0).start);
        if switched {
            self.pane.scroll = Scroll::tail();
        }
        if !self.full_results && !same_history {
            let start = if switched || changed {
                self.tools = Tools::default();
                0
            } else {
                self.contexts.len()
            };
            self.tools.append(entries, start);
        }
        if switched || reflow {
            self.live.clear();
            self.context_rows.clear();
            self.pane.doc = Document::new(width);
        }
        if rebuild {
            self.pane.selection = None;
        }
        if !continued {
            self.live_start = None;
            self.sync_history(node.id(), entries, options, rebuild, changed);
        }
        if stream.is_none() {
            self.live.clear();
        }
        self.node = Some(node.id());
        self.contexts = contexts;
        self.details = details;
        self.headings.revision = reasoning.revision;
        self.dirty = false;
        self.render_tail(node, stream, reasoning);
        let doc = &self.pane.doc;
        if let Some((start, selected)) = saved {
            let text = doc.text();
            let end = start + selected.len();
            self.pane.selection = if text.get(start..end) == Some(selected.as_str()) {
                Some(start..end)
            } else {
                text.match_indices(&selected)
                    .min_by_key(|(i, _)| i.abs_diff(start))
                    .map(|(i, _)| i..i + selected.len())
            };
        }
        if let Some(offset) = top {
            self.pane.scroll.top = doc.position(doc.text().floor_char_boundary(offset)).0;
        }
    }

    fn history_rows(&self) -> usize {
        self.context_rows.last().map_or(0, |rows| rows.end)
    }

    fn sync_history(
        &mut self,
        node: NodeId,
        entries: &[Context],
        options: DisplayOptions<'_>,
        rebuild: bool,
        changed: bool,
    ) {
        let DisplayOptions { details, reasoning } = options;
        let end = self.history_rows();
        let doc = &mut self.pane.doc;
        let mut cached = HashMap::new();
        self.headings.clear_from(self.context_rows.len());
        let old = if rebuild && !self.context_rows.is_empty() {
            for (index, (entry, rows)) in self
                .contexts
                .entries()
                .iter()
                .zip(self.context_rows.drain(..))
                .enumerate()
            {
                let expandable = matches!(
                    entry.data,
                    Kind::Prompt { .. }
                        | Kind::Message {
                            updates: Some(_),
                            ..
                        }
                );
                if (self.details == details || !expandable)
                    && !(changed && entry.message_data().is_some_and(|m| m.role.is_tool()))
                    && self.headings.reusable(index, reasoning, changed)
                {
                    cached.insert(&entry.id, rows);
                } else {
                    self.headings.clear(index);
                }
            }
            mem::replace(doc, Document::new(doc.width() as u16))
        } else {
            doc.truncate(end);
            Document::default()
        };
        for context in &entries[self.context_rows.len()..] {
            let start = doc.len();
            let before = &entries[..self.context_rows.len()];
            if let Some(rows) = cached.remove(&context.id) {
                doc.append_rows(&old, rows);
            } else if let Some(tool) = self.tools.items.get(&self.context_rows.len()) {
                tool.render(doc, context);
            } else {
                render_message(doc, context, details, &self.live, |part, row| {
                    self.headings
                        .register(reasoning, node, before, part, row - start)
                });
            }
            self.context_rows.push(start..doc.len());
        }
        self.history_bytes = doc.text().len();
    }

    fn render_tail(&mut self, node: &Node, stream: Option<&Stream>, reasoning: &Reasoning) {
        let doc = &mut self.pane.doc;
        self.headings.clear_from(self.context_rows.len());
        if node.phase().is_suspended() {
            doc.push(Span::styled(
                "◇ 等待审批    /approvals 查看",
                fg(GOLD).bold(),
            ));
            if let Some(call) = node.spawn() {
                doc.raw(call.tool(), fg(SKY));
            }
        } else if let Some(live) = stream {
            let start = *self.live_start.get_or_insert(doc.len());
            let mut offset = start;
            self.live.retain(|id, _| live.blocks.contains_key(id));
            for (&id, block) in &live.blocks {
                let cached = self.live.entry(id).or_default();
                let expanded = matches!(block.content, Content::Reasoning { .. })
                    && self.headings.register(
                        reasoning,
                        node.id(),
                        self.contexts.entries(),
                        id as usize,
                        offset - start,
                    );
                cached.sync(block, doc.width() as u16, expanded);
                doc.sync_rows(offset, &cached.doc);
                offset += cached.doc.len();
            }
            doc.truncate(offset);
            if !live.output.is_empty() {
                doc.raw(&live.output, fg(TEXT));
            }
            if let Some(progress) = &live.progress {
                doc.raw(progress, fg(GOLD));
            }
        } else if node.phase().is_running() {
            doc.push(Span::styled("◌ 正在请求…", fg(MINT)));
        } else if node.phase().is_awaiting() {
            doc.push(Span::styled("◷ 等待子实例…", fg(GOLD)));
        }
        if !node.pending().is_empty() {
            doc.push(Span::styled(
                format!("＋ 已排队 {} 条输入", node.pending().len()),
                fg(MUTED),
            ));
        }
    }
}

#[derive(Default)]
struct LiveBlock {
    source: Option<Arc<Block>>,
    expanded: bool,
    doc: Document,
    lines: Vec<(Line<'static>, usize)>,
}

impl LiveBlock {
    fn sync(&mut self, block: &Arc<Block>, width: u16, expanded: bool) {
        if self.doc.width() != usize::from(width) {
            self.doc = Document::new(width);
            self.lines.clear();
        } else if self.expanded == expanded
            && self
                .source
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, block) || old == block)
        {
            return;
        }
        let folded = !self.expanded
            && self
                .source
                .as_ref()
                .is_some_and(|old| matches!(old.content, Content::Reasoning { .. }));
        self.expanded = expanded;
        self.source = Some(Arc::clone(block));
        if let Content::Reasoning { content, .. } = &block.content {
            if expanded || !folded || self.doc.len() == 0 {
                self.doc.truncate(0);
                reasoning::render(&mut self.doc, content, expanded);
            }
            return;
        }
        let Content::Text { content } = &block.content else {
            self.doc.truncate(0);
            self.lines.clear();
            render_part(&mut self.doc, &block.content, true);
            return;
        };
        let text = clean(content);
        let lines = markdown_lines(&text, width);
        let keep = self
            .lines
            .iter()
            .zip(&lines)
            .take_while(|((a, _), b)| a == *b)
            .count();
        self.lines.truncate(keep);
        self.doc
            .truncate(self.lines.last().map_or(0, |(_, end)| *end));
        for line in lines.into_iter().skip(keep) {
            self.doc.push_line(&line);
            let owned = Line {
                style: line.style,
                alignment: line.alignment,
                spans: line
                    .spans
                    .into_iter()
                    .map(|s| Span::styled(s.content.into_owned(), s.style))
                    .collect(),
            };
            self.lines.push((owned, self.doc.len()));
        }
    }
}

fn markdown_lines(text: &str, width: u16) -> Vec<Line<'_>> {
    #[cfg(test)]
    MARKDOWN_PARSES.with(|n| n.set(n.get() + 1));
    let options = Options::new(Markdown).table_width(width);
    from_str_with_options(text, &options).lines
}

fn render_message(
    doc: &mut Document,
    context: &Context,
    details: bool,
    live: &HashMap<i64, LiveBlock>,
    mut expanded: impl FnMut(usize, usize) -> bool,
) {
    let Some(message) = context.message_data() else {
        return;
    };
    let start = doc.len();
    match message.role {
        Role::User | Role::Assistant => (),
        Role::Tool => doc.push(Span::styled("↳ 工具结果", fg(IRIS))),
        Role::System if !details => {
            doc.push(Span::styled("▸ 系统上下文    /context", fg(MUTED)));
            doc.push("");
            return;
        }
        Role::System => doc.push(Span::styled("▾ 系统上下文", fg(GOLD))),
        Role::Developer => doc.push(Span::styled("▾ 开发者", fg(GOLD))),
    };
    let aborted = context.stop_reason() == Some(StopReason::Aborted);
    if aborted
        && message.role.is_assistant()
        && matches!(message.content.as_slice(), [Content::Text { content }] if content == "aborted")
    {
        doc.push(Span::styled("已中止", fg(RED)));
        doc.push("");
        return;
    }
    let updates = matches!(
        context.data,
        Kind::Message {
            updates: Some(_),
            ..
        }
    );
    for (index, part) in message.content.iter().enumerate() {
        if index == 0 && updates && !details {
            doc.push(Span::styled("▸ 资源已更新    /context", fg(MUTED)));
        } else if let Content::Reasoning { content, .. } = part {
            reasoning::render(doc, content, expanded(index, doc.len()));
        } else if message.role.is_assistant()
            && let Some(cached) = live.get(&(index as i64))
            && cached
                .source
                .as_ref()
                .is_some_and(|block| &block.content == part)
        {
            doc.append_rows(&cached.doc, 0..cached.doc.len());
        } else {
            render_part(doc, part, message.role.is_assistant());
        }
    }
    if message.role.is_user() {
        doc.background(start, USER_BG);
    }
    if aborted {
        doc.push(Span::styled("已中止", fg(RED)));
    } else if let Some(usage) = message.meta.usage {
        let time = DateTime::from_timestamp_millis(context.at)
            .map(|t| t.with_timezone(&Local).format("%H:%M  ").to_string())
            .unwrap_or_default();
        doc.push(Span::styled(
            format!("{time}↑{}  ↓{}", usage.input_tokens, usage.output_tokens),
            fg(MUTED),
        ));
    }
    doc.push("");
}

fn pretty(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        _ => Cow::Owned(format!("{value:#}")),
    }
}

fn render_part(doc: &mut Document, part: &Content, markdown: bool) {
    match part {
        Content::Text { content } if markdown => {
            for line in markdown_lines(&clean(content), doc.width() as u16) {
                doc.push(line);
            }
        }
        Content::Text { content } => doc.raw(content, fg(TEXT)),
        Content::Reasoning { content, .. } => reasoning::render(doc, content, false),
        Content::ToolCallReq {
            call_name,
            call_arguments,
            ..
        } => {
            doc.raw(&format!("↳ {call_name}"), fg(IRIS).bold());
            if let Some(args) = call_arguments.as_deref().and_then(display_arguments) {
                doc.raw(&args, fg(MUTED));
            }
        }
        Content::ToolCallRes { call_id, content } => {
            doc.raw(&format!("└ {call_id}"), fg(IRIS));
            doc.raw(&pretty(content), fg(TEXT));
        }
        Content::Image { .. } => doc.raw("▧ 图片", fg(MUTED)),
        Content::File { source, .. } => doc.raw(
            &format!("▤ 文件  {}", source.as_deref().unwrap_or("附件")),
            fg(MUTED),
        ),
        Content::Audio { transcript, .. } => doc.raw(
            &format!("♫ 音频  {}", transcript.as_deref().unwrap_or("")),
            fg(MUTED),
        ),
    }
}
