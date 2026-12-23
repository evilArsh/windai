use super::layout::{Stack, fit};
use super::scroll::List;
use super::theme::{GOLD, IRIS, LINE, MINT, MUTED, PANEL, RED, SKY, SURFACE, TEXT, fg};
use crate::backend::{Catalog, View};
use agent::tree::{Node, NodeId, Outcome, Phase};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Block;
use unicode_width::UnicodeWidthStr;

const FAILED: (&str, &str, Color) = ("✖", "Failed", RED);
const DENIED: (&str, &str, Color) = ("⊘", "Denied", GOLD);

pub fn status(node: &Node) -> (&'static str, &'static str, Color) {
    match node.outcome() {
        Some(Outcome::Failed) => FAILED,
        Some(Outcome::Denied) => DENIED,
        Some(Outcome::Cancelled) => phase_status(Phase::Aborted),
        _ => phase_status(node.phase()),
    }
}

pub fn legend() -> String {
    [
        Phase::Idle,
        Phase::Running,
        Phase::Awaiting,
        Phase::Suspended,
        Phase::Done,
        Phase::Aborted,
    ]
    .map(phase_status)
    .into_iter()
    .chain([FAILED, DENIED])
    .map(|(icon, label, _)| format!("{icon} {label}"))
    .collect::<Vec<_>>()
    .join("  ")
}

fn phase_status(phase: Phase) -> (&'static str, &'static str, Color) {
    match phase {
        Phase::Idle => ("○", "Idle", MUTED),
        Phase::Running => ("▶", "Running", MINT),
        Phase::Awaiting => ("◷", "Waiting", SKY),
        Phase::Suspended => ("◆", "Approval", GOLD),
        Phase::Done => ("✔", "Done", IRIS),
        Phase::Aborted => ("✘", "Stopped", RED),
    }
}

pub fn name(node: &Node) -> String {
    node.spawn()
        .map(|s| s.tool.tool_name.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Root".into())
}

#[derive(Clone)]
pub enum Target {
    Node(NodeId),
    Module(String),
}

struct Item {
    target: Target,
    prefix: Line<'static>,
    label: String,
    suffix: String,
}

#[derive(Default)]
pub struct Layer {
    items: Vec<Item>,
    pub list: List,
    pub area: Rect,
}

impl Layer {
    pub fn target(&self) -> Option<Target> {
        self.items.get(self.list.selected).map(|i| i.target.clone())
    }

    fn draw(&mut self, frame: &mut Frame, panel: Rect) {
        self.area = panel;
        self.list.update(self.items.len(), self.area.height);
        if panel.is_empty() {
            return;
        }
        let width = usize::from(panel.width.saturating_sub(2));
        for (rect, (index, item)) in self
            .area
            .rows()
            .zip(self.items.iter().enumerate().skip(self.list.scroll.top))
        {
            let selected = matches!(item.target, Target::Node(_)) && self.list.selected == index;
            let room = width.saturating_sub(item.prefix.width() + item.suffix.width());
            let name = fit(&item.label, room);
            let mut line = item.prefix.clone();
            line.spans
                .insert(0, Span::styled(if selected { "▎" } else { " " }, fg(MINT)));
            let gap = room.saturating_sub(name.width());
            line.push_span(Span::styled(name, fg(TEXT)));
            if !item.suffix.is_empty() {
                line.push_span(Span::raw(" ".repeat(gap)));
                line.push_span(Span::styled(item.suffix.as_str(), fg(MUTED)));
            }
            frame.render_widget(
                if selected {
                    line.style(Style::new().bg(SURFACE))
                } else {
                    line
                },
                rect,
            );
        }
        self.list.scroll.draw(frame, self.area);
    }
}

pub struct Sidebar {
    pub visible: bool,
    pub layers: Vec<Layer>,
    pub stack: Stack,
    show_tools: bool,
    tool_count: usize,
}

impl Default for Sidebar {
    fn default() -> Self {
        let layers = vec![Layer::default(), Layer::default()];
        Self {
            visible: false,
            stack: Stack::new(layers.len()),
            layers,
            show_tools: false,
            tool_count: 0,
        }
    }
}

impl Sidebar {
    pub fn toggle_tools(&mut self, view: &View) {
        self.show_tools = !self.show_tools;
        self.layers[0].list.scroll.follow = false;
        self.tree(view, false);
    }

    pub fn tree(&mut self, view: &View, reset: bool) {
        let layer = &mut self.layers[0];
        if reset {
            layer.list = List::default();
        }
        let selected = match layer.target() {
            Some(Target::Node(id)) if !reset => Some(id),
            _ => None,
        };
        let mut selection = 0;
        self.tool_count = 0;
        layer.items.clear();
        let Some(root) = view.root() else { return };
        let mut stack = vec![(root, String::new(), true)];
        while let Some((node, prefix, last)) = stack.pop() {
            let row = layer.items.len();
            if selected == Some(node.id()) {
                selection = row;
            }
            let branch = if node.parent().is_none() {
                ""
            } else if last {
                "└─"
            } else {
                "├─"
            };
            let (icon, _, color) = status(node);
            let detached = if node.spawn().is_some_and(|s| s.is_detached()) {
                "↗"
            } else {
                ""
            };
            layer.items.push(Item {
                target: Target::Node(node.id()),
                prefix: Line::from(vec![
                    Span::styled(format!("{prefix}{branch}#{} ", node.id()), fg(MUTED)),
                    Span::styled(format!("{icon} "), fg(color).bold()),
                    Span::styled(detached, fg(SKY)),
                ]),
                label: name(node),
                suffix: String::new(),
            });
            let child_prefix = if node.parent().is_none() {
                String::new()
            } else if prefix.len() > 32 {
                "… ".into()
            } else {
                prefix + if last { "  " } else { "│ " }
            };
            let mut last = true;
            for &id in node.children().iter().rev() {
                let Some(child) = view.node(id) else { continue };
                if !child.is_model() {
                    self.tool_count += 1;
                    if !self.show_tools {
                        if selected == Some(id) {
                            selection = row;
                        }
                        continue;
                    }
                }
                stack.push((child, child_prefix.clone(), last));
                last = false;
            }
        }
        if layer.list.selected != selection {
            layer.list.update(layer.items.len(), layer.area.height);
            layer.list.select(selection);
        }
    }

    pub fn modules(&mut self, catalog: &Catalog) {
        self.layers[1].items = catalog
            .snapshot
            .mods
            .iter()
            .map(|module| Item {
                target: Target::Module(module.name().to_owned()),
                prefix: Line::styled("◇ ", fg(MUTED)),
                label: module.name().to_owned(),
                suffix: format!("v{}", module.manifest().version),
            })
            .collect();
    }

    pub fn tool_switch(&self) -> Rect {
        let panel = self.stack.panels[0];
        Rect {
            height: u16::from(panel.height > 1),
            ..panel
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.stack.split(area);
        if area.is_empty() {
            return;
        }
        frame.render_widget(Block::new().style(Style::new().bg(PANEL)), area);
        let switch = self.tool_switch();
        let arrow = if self.show_tools { "▾" } else { "▸" };
        frame.render_widget(
            Line::from(vec![
                Span::styled(format!(" {arrow} Tools"), fg(MINT).bold()),
                Span::styled(format!(" ({})  F9", self.tool_count), fg(MUTED)),
            ]),
            switch,
        );
        for (i, layer) in self.layers.iter_mut().enumerate() {
            let mut panel = self.stack.panels[i];
            if i == 0 {
                panel.y += switch.height;
                panel.height -= switch.height;
            }
            layer.draw(frame, panel);
        }
        for &divider in &self.stack.dividers {
            let line = "─".repeat(usize::from(divider.width));
            frame.render_widget(Span::styled(line, fg(LINE)), divider);
            frame.render_widget(Line::styled(" ⇕ ", fg(MUTED).bg(PANEL)).centered(), divider);
        }
    }
}
