use super::layout::{Stack, fit};
use super::scroll::List;
use super::theme::{GOLD, IRIS, LINE, MINT, MUTED, PANEL, RED, SKY, SURFACE, TEXT, fg};
use super::tool_name;
use crate::backend::{Catalog, View};
use agent::tree::{Node, NodeId, Phase};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Block;
use unicode_width::UnicodeWidthStr;

pub fn status(phase: Phase) -> (&'static str, &'static str, Color) {
    match phase {
        Phase::Idle => ("○", "空闲", MUTED),
        Phase::Running => ("▶", "运行", MINT),
        Phase::Awaiting => ("◷", "等待", SKY),
        Phase::Suspended => ("◆", "审批", GOLD),
        Phase::Done => ("✔", "完成", IRIS),
        Phase::Aborted => ("✘", "中止", RED),
    }
}

pub fn name(node: &Node) -> String {
    node.spawn()
        .map(|s| tool_name(s.tool()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "根实例".into())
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

pub struct Layer {
    title: &'static str,
    items: Vec<Item>,
    pub list: List,
    pub area: Rect,
}

impl Layer {
    fn new(title: &'static str) -> Self {
        Self {
            title,
            items: Vec::new(),
            list: List::default(),
            area: Rect::ZERO,
        }
    }

    pub fn target(&self) -> Option<Target> {
        self.items.get(self.list.selected).map(|i| i.target.clone())
    }

    fn draw(&mut self, frame: &mut Frame, panel: Rect) {
        self.area = Rect::new(
            panel.x,
            panel.y + 1,
            panel.width,
            panel.height.saturating_sub(1),
        );
        self.list.update(self.items.len(), self.area.height);
        if panel.is_empty() {
            return;
        }
        let title = Line::from(vec![
            Span::styled(self.title, fg(SKY).bold()),
            Span::styled(format!("  {}", self.items.len()), fg(MUTED)),
        ]);
        frame.render_widget(
            title.style(Style::new().bg(SURFACE)),
            Rect { height: 1, ..panel },
        );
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
    pub visible: Option<bool>,
    pub layers: Vec<Layer>,
    pub stack: Stack,
}

impl Default for Sidebar {
    fn default() -> Self {
        let layers = vec![Layer::new(" ◈ 实例树"), Layer::new(" ◫ 已启用 Mod")];
        Self {
            visible: None,
            stack: Stack::new(layers.len()),
            layers,
        }
    }
}

impl Sidebar {
    pub fn tree(&mut self, view: &View, reset: bool) {
        let layer = &mut self.layers[0];
        if reset {
            layer.list = List::default();
        }
        layer.items.clear();
        let Some(root) = view.root() else { return };
        let mut stack = vec![(root, String::new(), true)];
        while let Some((node, prefix, last)) = stack.pop() {
            let branch = if node.parent().is_none() {
                ""
            } else if last {
                "└─"
            } else {
                "├─"
            };
            let (icon, _, color) = status(node.phase());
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
            for (i, id) in node.children().iter().enumerate().rev() {
                if let Some(child) = view.node(*id) {
                    stack.push((child, child_prefix.clone(), i + 1 == node.children().len()));
                }
            }
        }
    }

    pub fn modules(&mut self, catalog: &Catalog) {
        self.layers[1].items = catalog
            .snapshot
            .mods
            .iter()
            .map(|module| Item {
                target: Target::Module(module.name.clone()),
                prefix: Line::styled("◇ ", fg(MUTED)),
                label: module.name.clone(),
                suffix: format!("v{}", module.version),
            })
            .collect();
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.stack.split(area);
        if area.is_empty() {
            return;
        }
        frame.render_widget(Block::new().style(Style::new().bg(PANEL)), area);
        for (i, layer) in self.layers.iter_mut().enumerate() {
            layer.draw(frame, self.stack.panels[i]);
        }
        for &divider in &self.stack.dividers {
            let line = "─".repeat(usize::from(divider.width));
            frame.render_widget(Span::styled(line, fg(LINE)), divider);
            frame.render_widget(Line::styled(" ⇕ ", fg(MUTED).bg(PANEL)).centered(), divider);
        }
    }
}
