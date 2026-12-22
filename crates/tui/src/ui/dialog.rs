mod pages;
mod resources;

use super::Notice;
use super::input::Editor;
use super::layout::{centered, fit, inset, session_label};
use super::logs::LogView;
use super::scroll::{List, Scroll};
use super::sidebar::{name, status};
use super::text::Document;
use super::theme::{BG, GOLD, LINE, MINT, MUTED, PANEL, SKY, SURFACE, TEXT, fg};
use super::transcript::{DisplayOptions, Transcript};
use super::usage;
use crate::backend::{Catalog, Current, Request, Resource, SessionRow};
use crate::logging::History;
use agent::tree::NodeId;
use chrono::{DateTime, Local};
use pages::TABS;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
use unicode_width::UnicodeWidthStr;

pub(super) fn help_text() -> String {
    let mut doc = Document::new(100);
    pages::help(&mut doc);
    doc.text().to_owned()
}

pub enum Dialog {
    Node(NodeId),
    Module(String),
    Sessions(Vec<SessionRow>),
    Manage,
    Models,
    Diagnostics,
    Logs(LogView),
    Usage,
    Help,
}

struct Row {
    index: usize,
    heading: bool,
}

impl Row {
    fn item(index: usize) -> Self {
        Self {
            index,
            heading: false,
        }
    }
}

pub struct Popup {
    pub kind: Dialog,
    pub area: Rect,
    pub body: Rect,
    pub tabs: Vec<Rect>,
    pub list: List,
    pub transcript: Transcript,
    pub filter: Editor,
    visible: Vec<Row>,
    tab: usize,
}

impl Popup {
    pub fn new(kind: Dialog) -> Self {
        let mut transcript = Transcript::for_popup();
        if matches!(kind, Dialog::Logs(_)) {
            transcript.pane.scroll = Scroll::tail();
        }
        Self {
            kind,
            area: Rect::ZERO,
            body: Rect::ZERO,
            tabs: Vec::new(),
            list: List::default(),
            transcript,
            filter: Editor::default(),
            visible: Vec::new(),
            tab: 0,
        }
    }

    pub fn is_list(&self) -> bool {
        matches!(self.kind, Dialog::Sessions(_) | Dialog::Manage) || self.models()
    }

    pub fn has_tabs(&self) -> bool {
        !self.tab_labels().is_empty()
    }

    fn tab_labels(&self) -> &'static [&'static str] {
        match self.kind {
            Dialog::Manage => &["Mods", "Models"],
            Dialog::Module(_) => &TABS,
            _ => &[],
        }
    }

    fn models(&self) -> bool {
        matches!(self.kind, Dialog::Models) || (self.has_tabs() && self.tab == 1)
    }

    pub fn scroll(&mut self) -> &mut Scroll {
        if self.is_list() {
            &mut self.list.scroll
        } else {
            &mut self.transcript.pane.scroll
        }
    }

    pub fn heading(&self, index: usize) -> bool {
        self.visible.get(index).is_some_and(|row| row.heading)
    }

    pub fn step(&mut self, by: isize) {
        self.list.step(by);
        if self.heading(self.list.selected) {
            self.list.step(if by < 0 && self.list.selected > 0 {
                -1
            } else {
                1
            });
        }
    }

    pub fn action(&self, catalog: &Catalog) -> Option<Request> {
        let i = self.list.selected;
        if self.models() {
            let row = self.visible.get(i).filter(|row| !row.heading)?;
            let model = catalog.snapshot.models.get(row.index)?;
            return Some(Request::SetEnabled(
                Resource::Model(model.id.clone()),
                !model.enabled,
            ));
        }
        match &self.kind {
            Dialog::Sessions(items) => Some(Request::Resume(
                items.get(self.visible.get(i)?.index)?.id.clone(),
            )),
            Dialog::Manage => {
                let item = Resource::Mod(catalog.snapshot.installed.get(i)?.name().to_owned());
                let enabled = !catalog.selected(&item);
                Some(Request::SetEnabled(item, enabled))
            }
            _ => None,
        }
    }

    pub fn change_tab(&mut self, by: isize) {
        self.set_tab(
            (self.tab as isize + by).rem_euclid(self.tab_labels().len() as isize) as usize,
        );
    }

    pub fn set_tab(&mut self, index: usize) {
        self.tab = index;
        self.list = List::default();
        self.visible.clear();
        self.transcript = Transcript::for_popup();
    }

    fn draw_tabs(&mut self, frame: &mut Frame) {
        self.tabs.clear();
        let labels = self.tab_labels();
        let padded = labels.iter().map(|s| s.width() + 3).sum::<usize>() - 1;
        let compact = usize::from(self.body.width) < padded;
        let mut x = self.body.x;
        let mut y = self.body.y;
        for (i, label) in labels.iter().enumerate() {
            let style = if i == self.tab {
                fg(BG).bg(MINT).bold()
            } else {
                fg(MUTED).bg(SURFACE)
            };
            let text = if compact {
                label.to_string()
            } else {
                format!(" {label} ")
            };
            let width = text.width() as u16;
            if x + width > self.body.right() {
                x = self.body.x;
                y += 1;
            }
            let rect = Rect::new(x, y, width, 1).intersection(self.body);
            self.tabs.push(rect);
            frame.render_widget(Span::styled(text, style), rect);
            x = rect.right().saturating_add(1);
        }
        let rows = (y + 2 - self.body.y).min(self.body.height.saturating_sub(1));
        self.body.y += rows;
        self.body.height -= rows;
    }

    pub(super) fn feedback(&self, frame: &mut Frame, notice: &Notice) {
        let bottom = if self.area.height >= 8 { 2 } else { 1 };
        let area = Rect::new(
            self.area.x + 1,
            self.area.bottom().saturating_sub(bottom),
            self.area.width.saturating_sub(2),
            1,
        );
        let text = fit(&notice.text, area.width.into());
        frame.render_widget(Clear, area);
        frame.render_widget(
            Line::styled(text, fg(notice.color).bg(SURFACE).bold()).centered(),
            area,
        );
    }

    pub fn layout(&mut self, screen: Rect, input: Rect, catalog: &Catalog) {
        let list_height = |count: usize| (count.clamp(4, 32) as u16) + 4;
        let (width, height) = match &self.kind {
            Dialog::Node(_) | Dialog::Logs(_) => (110, 44),
            Dialog::Module(_) => (78, 21),
            Dialog::Sessions(items) => (90, list_height(items.len()) + 1),
            Dialog::Models => return self.layout_models(input, catalog),
            Dialog::Manage => {
                let count = if self.models() {
                    catalog.snapshot.models.len()
                } else {
                    catalog.snapshot.installed.len()
                };
                (78, list_height(count) + 5)
            }
            Dialog::Diagnostics | Dialog::Help => (78, 28),
            Dialog::Usage => (48, 14),
        };
        let mut bounds = screen;
        let above_input = input.y.saturating_sub(screen.y);
        if !matches!(self.kind, Dialog::Sessions(_)) && above_input >= 8 {
            bounds.height = above_input;
        }
        self.area = centered(
            bounds,
            screen.width.saturating_sub(6).min(width),
            screen.height.saturating_sub(4).min(height),
        );
        if self.area.width < 26 || self.area.height < 8 {
            self.area = bounds;
        }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        current: &Current,
        catalog: &Catalog,
        options: DisplayOptions<'_>,
        logs: &History,
    ) {
        let screen = frame.area();
        let title = match &self.kind {
            Dialog::Module(name) => format!("◇ {name}"),
            Dialog::Sessions(_) => "Switch sessions".into(),
            Dialog::Manage => "Manage Mods".into(),
            Dialog::Models => {
                let selected = catalog.snapshot.models.iter().filter(|m| m.enabled).count();
                format!("Models {selected}/{}", catalog.snapshot.models.len())
            }
            Dialog::Logs(view) => view.title(logs, &self.transcript.pane),
            Dialog::Diagnostics => "Mod diagnostics".into(),
            Dialog::Help => "Help".into(),
            Dialog::Usage => "Token usage".into(),
            Dialog::Node(id) => {
                let Some(node) = current.view.node(*id) else {
                    return;
                };
                let (icon, phase, _) = status(node.phase());
                format!("#{id}  {}   {icon} {phase}", name(node))
            }
        };
        let title = fit(&title, self.area.width.saturating_sub(8).into());
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .style(fg(TEXT).bg(PANEL))
            .border_style(fg(LINE))
            .title(Span::styled(format!(" {title} "), fg(MINT).bold()))
            .title(Line::styled(" × ", fg(MUTED)).right_aligned());
        let drawer = matches!(self.kind, Dialog::Models);
        if !drawer {
            frame.buffer_mut().set_style(screen, Style::new().dim());
        }
        frame.render_widget(Clear, self.area);
        if drawer && self.area.height < 4 {
            self.body = self.area;
            frame.render_widget(Block::new().style(fg(TEXT).bg(PANEL)), self.area);
        } else {
            frame.render_widget(block, self.area);
            self.body = inset(
                self.area,
                2,
                if !drawer && self.area.height >= 8 {
                    2
                } else {
                    1
                },
            );
        }
        if self.has_tabs() {
            self.draw_tabs(frame);
        }
        let width = self.body.width.saturating_sub(1).max(1);
        match &mut self.kind {
            Dialog::Logs(view) => view.sync(&mut self.transcript.pane, width, logs),
            Dialog::Sessions(items) => {
                let row = Rect {
                    height: 1,
                    ..self.body
                };
                let label = Span::styled("Find ", fg(SKY));
                let offset = label.width() as u16;
                frame.render_widget(label, row);
                let input = Rect::new(row.x + offset, row.y, row.width.saturating_sub(offset), 1);
                self.filter.layout(input.width.saturating_sub(1));
                self.filter.draw(frame, input, true);
                self.body.y += 1;
                self.body.height = self.body.height.saturating_sub(1);
                let filter = self.filter.value.to_lowercase();
                self.visible = items
                    .iter()
                    .enumerate()
                    .filter(|(_, session)| {
                        filter.is_empty()
                            || session.id.to_lowercase().contains(&filter)
                            || session
                                .title
                                .as_ref()
                                .is_some_and(|s| s.to_lowercase().contains(&filter))
                    })
                    .map(|(i, _)| Row::item(i))
                    .collect();
                draw_list(frame, self.body, &mut self.list, self.visible.len(), |i| {
                    let item = &items[self.visible[i].index];
                    let busy = current.busy.contains(&item.id);
                    let (icon, color) = match (current.id == item.id, busy) {
                        (true, true) => ("◆▶", MINT),
                        (true, false) => ("◆ ", SKY),
                        (false, true) => (" ▶", MINT),
                        _ => ("  ", MUTED),
                    };
                    let stamp = DateTime::from_timestamp_millis(item.modified_ms)
                        .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M").to_string())
                        .unwrap_or_default();
                    let label = item.title.as_deref().unwrap_or(&item.id);
                    let time = if width >= 34 {
                        format!("{stamp}  ")
                    } else {
                        String::new()
                    };
                    let id = if width >= 46 && item.title.is_some() {
                        format!("{}  ", session_label(&item.id))
                    } else {
                        String::new()
                    };
                    let room = usize::from(width).saturating_sub(4 + time.width() + id.width());
                    Line::from(vec![
                        Span::styled(format!("{icon} {time}"), fg(color)),
                        Span::styled(id, fg(MUTED)),
                        Span::styled(fit(label, room), fg(TEXT)),
                    ])
                });
                return;
            }
            Dialog::Models => return self.draw_quick_models(frame, catalog),
            Dialog::Manage | Dialog::Module(_) if self.tab == 1 => {
                return self.draw_models(frame, catalog);
            }
            Dialog::Manage => {
                self.draw_mods(frame, catalog);
                return;
            }
            Dialog::Node(id) => {
                if let Some(node) = current.view.node(*id) {
                    self.transcript
                        .sync(self.body, node, current.view.live.get(id), options);
                }
            }
            Dialog::Module(_) | Dialog::Help | Dialog::Usage | Dialog::Diagnostics => {
                let pane = &mut self.transcript.pane;
                if pane.doc.width() != usize::from(width) || self.transcript.dirty {
                    pane.doc = Document::new(width);
                    self.transcript.dirty = false;
                    pane.selection = None;
                    match &self.kind {
                        Dialog::Module(name) => {
                            pages::module(&mut pane.doc, name, catalog, self.tab)
                        }
                        Dialog::Diagnostics => pages::diagnostics(&mut pane.doc, catalog),
                        Dialog::Usage => usage::details(&mut pane.doc, &current.view, catalog),
                        _ => pages::help(&mut pane.doc),
                    }
                }
            }
        }
        self.transcript.pane.draw(frame, self.body);
    }
}

fn draw_list(
    frame: &mut Frame,
    area: Rect,
    list: &mut List,
    count: usize,
    row: impl Fn(usize) -> Line<'static>,
) {
    list.update(count, area.height);
    if count == 0 {
        frame.render_widget(Span::styled("No matches", fg(GOLD)), area);
    }
    for (rect, i) in area.rows().zip(list.scroll.top..count) {
        let mut line = row(i);
        let style = if list.selected == i {
            line.spans.insert(0, Span::styled("›", fg(MINT)));
            Style::new().bg(SURFACE).bold()
        } else {
            line.spans.insert(0, Span::raw(" "));
            Style::default()
        };
        frame.render_widget(line.style(style), rect);
    }
    list.scroll.draw(frame, area);
}
