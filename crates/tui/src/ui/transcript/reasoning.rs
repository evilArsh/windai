use super::Transcript;
use crate::ui::text::Document;
use crate::ui::theme::{SECONDARY_BG, SECONDARY_TEXT, SECONDARY_TITLE, fg};
use agent::context::Context;
use agent::tree::NodeId;
use ratatui::text::{Line, Span};
use std::collections::{BTreeMap, HashSet};

#[derive(Hash, Eq, PartialEq, Clone)]
struct Key {
    node: NodeId,
    previous: String,
    part: usize,
}

#[derive(Default)]
pub struct Reasoning {
    expanded: HashSet<Key>,
    pub(super) revision: u64,
}

struct Heading {
    key: Key,
    expanded: bool,
    offset: usize,
}

#[derive(Default)]
pub(super) struct Headings {
    rows: BTreeMap<usize, Vec<Heading>>,
    pub revision: u64,
}

impl Headings {
    pub fn clear_from(&mut self, entry: usize) {
        while self.rows.last_key_value().is_some_and(|(&i, _)| i >= entry) {
            self.rows.pop_last();
        }
    }

    pub fn shift(&mut self, entry: usize, offset: usize, diff: isize) {
        if let Some(headings) = self.rows.get_mut(&entry) {
            for heading in headings.iter_mut().filter(|h| h.offset > offset) {
                heading.offset = heading.offset.saturating_add_signed(diff);
            }
        }
    }

    pub fn clear(&mut self, entry: usize) {
        self.rows.remove(&entry);
    }

    pub fn reusable(&self, entry: usize, opened: &Reasoning, moved: bool) -> bool {
        self.rows.get(&entry).is_none_or(|rows| {
            !moved
                && rows
                    .iter()
                    .all(|h| opened.expanded.contains(&h.key) == h.expanded)
        })
    }

    pub fn register(
        &mut self,
        opened: &Reasoning,
        node: NodeId,
        before: &[Context],
        part: usize,
        offset: usize,
    ) -> bool {
        let key = Key {
            node,
            previous: before.last().map(|ctx| ctx.id.clone()).unwrap_or_default(),
            part,
        };
        let expanded = opened.expanded.contains(&key);
        self.rows.entry(before.len()).or_default().push(Heading {
            key,
            expanded,
            offset,
        });
        expanded
    }
}

impl Transcript {
    pub fn toggle_reasoning(&mut self, opened: &mut Reasoning, at: Option<usize>) -> bool {
        let scroll = &mut self.pane.scroll;
        let target = self
            .headings
            .rows
            .iter()
            .rev()
            .find_map(|(&entry, headings)| {
                let start = self
                    .context_rows
                    .get(entry)
                    .map(|r| r.start)
                    .or(self.live_start)?;
                headings.iter().rev().find_map(|heading| {
                    let row = start + heading.offset + 1;
                    let matches = at.map_or_else(
                        || (scroll.top..scroll.top + scroll.height).contains(&row),
                        |at| row == at,
                    );
                    matches.then_some(&heading.key)
                })
            });
        let Some(key) = target else { return false };
        if !opened.expanded.remove(key) {
            opened.expanded.insert(key.clone());
        }
        opened.revision += 1;
        self.pane.selection = None;
        scroll.follow = false;
        true
    }
}

pub(super) fn render(doc: &mut Document, content: &str, expanded: bool) {
    let marker = if expanded { "▾ " } else { "▸ " };
    doc.block(SECONDARY_BG, |doc| {
        doc.push(Line::from(vec![
            Span::styled(marker, fg(SECONDARY_TEXT)),
            Span::styled("thinking", fg(SECONDARY_TITLE).bold()),
        ]));
        if expanded {
            doc.prefixed(Span::raw("  "), content, fg(SECONDARY_TEXT).italic());
        }
    });
}
