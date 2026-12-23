mod reasoning;
mod tools;

use super::arguments::display_arguments;
use super::scroll::Scroll;
#[cfg(test)]
use super::tests::MARKDOWN_PARSES;
use super::text::{Document, clean};
use super::theme::{
    GOLD, MINT, MUTED, Markdown, RED, SECONDARY_BG, SECONDARY_TEXT, SECONDARY_TITLE, SKY, TEXT,
    USER_BG, fg,
};
use super::tool_name;
use crate::backend::{Stream, View};
use agent::block::Block;
use agent::context::{Context, Contexts, Kind, StopReason};
use agent::tree::{Node, NodeId};
use ai::{Content, Role};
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
    popup: bool,
    live: HashMap<i64, LiveBlock>,
    live_start: Option<usize>,
    details: bool,
    pub dirty: bool,
}

impl Transcript {
    pub fn for_popup() -> Self {
        Self {
            popup: true,
            ..Self::default()
        }
    }

    pub fn sync(&mut self, area: Rect, node: &Node, view: &View, options: DisplayOptions<'_>) {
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
        let stream = view
            .live
            .get(&node.id())
            .filter(|_| !node.phase().is_suspended());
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
            && self.tools.is_empty()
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
            .filter(|r| rebuild || r.end > self.history_bytes || !self.tools.is_empty())
            .and_then(|r| Some((r.start, self.pane.selected()?.to_owned())));
        let top = (reflow && !switched && !self.pane.scroll.follow)
            .then(|| self.pane.doc.hit(self.pane.scroll.top, 0).start);
        if switched {
            self.pane.scroll = Scroll::tail();
        }
        if switched || changed {
            self.tools = Tools::default();
        }
        if switched || !same_history {
            self.tools.index(
                &contexts,
                if switched || changed {
                    0
                } else {
                    self.contexts.len()
                },
            );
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
        self.refresh_tools(node, view);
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
                let expandable =
                    matches!(entry.data, Kind::Prompt { .. }) || !entry.prompts().is_empty();
                if (self.details == details || !expandable)
                    && !entry.message_data().is_some_and(|m| {
                        m.content.iter().any(|p| {
                            matches!(p, Content::ToolCallReq { .. } | Content::ToolCallRes { .. })
                        })
                    })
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
            } else {
                render_message(
                    doc,
                    context,
                    details,
                    &self.live,
                    |part, row| {
                        self.headings
                            .register(reasoning, node, before, part, row - start)
                    },
                    |doc, part| self.tools.render(doc, start, entries, (before.len(), part)),
                );
            }
            self.context_rows.push(start..doc.len());
        }
        self.history_bytes = doc.text().len();
    }

    fn render_tail(&mut self, node: &Node, stream: Option<&Stream>, reasoning: &Reasoning) {
        let doc = &mut self.pane.doc;
        self.headings.clear_from(self.context_rows.len());
        self.tools.begin_tail(stream);
        if node.phase().is_suspended() {
            doc.push(Span::styled("◆ Needs approval", fg(GOLD).bold()));
            if let Some(call) = node.spawn() {
                doc.raw(&call.tool.tool_name, fg(SKY));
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
                if matches!(block.content, Content::ToolCallReq { .. }) {
                    cached.doc = Document::new(doc.width() as u16);
                    cached.source = None;
                    self.tools.render_live(
                        &mut cached.doc,
                        id as usize,
                        &block.content,
                        offset - start,
                    );
                } else {
                    cached.sync(block, doc.width() as u16, expanded);
                }
                doc.sync_rows(offset, &cached.doc);
                offset += cached.doc.len();
            }
            doc.truncate(offset);
            if !self.tools.has_running_call()
                && (live.truncated || !live.output.is_empty() || live.progress.is_some())
            {
                doc.block(SECONDARY_BG, |doc| {
                    if live.truncated {
                        doc.raw("Earlier output removed · last 64 KiB", fg(SECONDARY_TEXT));
                    }
                    if !live.output.is_empty() {
                        doc.raw(&live.output, fg(SECONDARY_TEXT));
                    }
                    if let Some(progress) = &live.progress {
                        doc.raw(progress, fg(SECONDARY_TEXT));
                    }
                });
            }
        } else if self.popup && node.phase().is_running() && !self.tools.has_running_call() {
            doc.push(Span::styled("◌ Requesting…", fg(MINT)));
        } else if self.popup && node.phase().is_awaiting() && !self.tools.has_running_call() {
            doc.push(Span::styled("◷ Waiting for children…", fg(GOLD)));
        }
        if !node.pending().is_empty() {
            doc.push(Span::styled(
                format!("+ {} queued", node.pending().len()),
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
    mut tool: impl FnMut(&mut Document, usize),
) {
    let Some(message) = context.message_data() else {
        return;
    };
    match message.role {
        Role::User | Role::Assistant | Role::Tool => (),
        Role::System if !details => {
            doc.push(Span::styled("▸ System context", fg(MUTED)));
            doc.push("");
            return;
        }
        Role::System => doc.push(Span::styled("▾ System context", fg(GOLD))),
        Role::Developer => doc.push(Span::styled("▾ Developer", fg(GOLD))),
    };
    let aborted = context.stop_reason() == Some(StopReason::Aborted);
    if aborted
        && message.role.is_assistant()
        && matches!(message.content.as_slice(), [Content::Text { content }] if content == "aborted")
    {
        doc.push(Span::styled("Stopped", fg(RED)));
        doc.push("");
        return;
    }
    if !context.prompts().is_empty() {
        let label = if context.has_prompt_sync() {
            "Resources updated"
        } else {
            "Additional context"
        };
        if details {
            doc.push(Span::styled(format!("▾ {label}"), fg(GOLD)));
            for part in context.prompts() {
                render_part(doc, part, false);
            }
        } else {
            doc.push(Span::styled(format!("▸ {label}"), fg(MUTED)));
        }
    }
    let start = doc.len();
    let mut render = |doc: &mut Document| {
        for (index, part) in message.content.iter().enumerate() {
            if !message.role.is_system()
                && matches!(
                    part,
                    Content::ToolCallReq { .. } | Content::ToolCallRes { .. }
                )
            {
                tool(doc, index);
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
    };
    if message.role.is_user() {
        doc.block(USER_BG, render);
    } else {
        render(doc);
    }
    if doc.len() == start
        && message
            .content
            .iter()
            .any(|p| matches!(p, Content::ToolCallRes { .. }))
    {
        return;
    }
    if !message.role.is_tool() {
        match context.stop_reason() {
            Some(StopReason::Aborted) => doc.push(Span::styled("Stopped", fg(RED))),
            Some(StopReason::Failed) => doc.push(Span::styled("Failed", fg(RED))),
            Some(StopReason::Denied) => doc.push(Span::styled("Denied", fg(GOLD))),
            _ => (),
        }
    }
    if !doc.ends_with_block() {
        doc.push("");
    }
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
            doc.block(SECONDARY_BG, |doc| {
                doc.raw(&tool_name(call_name), fg(SECONDARY_TITLE).bold());
                if let Some(args) = call_arguments.as_deref().and_then(display_arguments) {
                    tools::detail(doc, "Args", &args);
                }
            });
        }
        Content::ToolCallRes { content, .. } => {
            doc.block(SECONDARY_BG, |doc| {
                tools::detail(doc, "Out", &pretty(content))
            });
        }
        Content::Image { .. } => doc.raw("▧ Image", fg(MUTED)),
        Content::File { source, .. } => doc.raw(
            &format!("▤ File  {}", source.as_deref().unwrap_or("Attachment")),
            fg(MUTED),
        ),
        Content::Audio { transcript, .. } => doc.raw(
            &format!("♫ Audio  {}", transcript.as_deref().unwrap_or("")),
            fg(MUTED),
        ),
    }
}
