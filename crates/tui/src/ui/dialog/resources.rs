use super::{Dialog, Popup, Row, draw_list};
use crate::backend::Catalog;
use crate::ui::layout::fit;
use crate::ui::model_name;
use crate::ui::text::clean;
use crate::ui::theme::{GOLD, MINT, MUTED, RED, SKY, TEXT, fg};
use ai::Provider;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use std::collections::BTreeMap;
use unicode_width::UnicodeWidthStr;

const UNAVAILABLE: &str = "Unavailable";

fn provider_label(id: &str) -> &str {
    if id.is_empty() {
        return "Unspecified";
    }
    id.parse::<Provider>()
        .map_or(id, |provider| provider.preset().name)
}

fn checkbox(width: u16, name: &str, checked: bool, available: bool, detail: &str) -> Line<'static> {
    let (mark, color) = if checked {
        ("✓", MINT)
    } else {
        ("○", MUTED)
    };
    let status = if available {
        ""
    } else if width < 22 {
        "!"
    } else {
        UNAVAILABLE
    };
    let room = usize::from(width).saturating_sub(status.width() + 6);
    let name = fit(name, room);
    let mut line = Line::from(vec![
        Span::styled(format!(" {mark} "), fg(color)),
        Span::styled(name, fg(if checked { TEXT } else { MUTED })),
    ]);
    let space = usize::from(width).saturating_sub(line.width() + status.width() + 2);
    if !detail.is_empty() && space >= detail.width() + 2 + usize::from(!available) {
        let gap = " ".repeat(space - detail.width() - usize::from(!available));
        line.push_span(Span::styled(format!("{gap}{detail}"), fg(MUTED)));
    }
    if !available {
        let gap = " ".repeat(usize::from(width).saturating_sub(line.width() + status.width() + 2));
        line.push_span(Span::raw(gap));
        line.push_span(Span::styled(status, fg(RED)));
    }
    line
}

impl Popup {
    pub(super) fn draw_mods(&mut self, frame: &mut Frame, catalog: &Catalog) {
        let area = self.body;
        let installed = &catalog.snapshot.installed;
        if installed.is_empty() {
            self.list.update(0, area.height);
            frame.render_widget(Span::styled("No Mods", fg(GOLD)), area);
            return;
        }
        draw_list(frame, area, &mut self.list, installed.len(), |i| {
            let name = installed[i].name();
            checkbox(
                area.width,
                name,
                catalog.snapshot.enabled_mods.contains(name),
                true,
                "",
            )
        });
    }

    fn group_models(&mut self, catalog: &Catalog) {
        self.visible.clear();
        let mut groups = BTreeMap::new();
        for (index, model) in catalog.snapshot.models.iter().enumerate() {
            groups
                .entry(&model.provider)
                .or_insert_with(Vec::new)
                .push(index);
        }
        for indices in groups.into_values() {
            self.visible.push(Row {
                index: indices[0],
                heading: true,
            });
            self.visible.extend(indices.into_iter().map(Row::item));
        }
    }

    pub fn refresh_models(&mut self, previous: &Catalog, catalog: &Catalog) {
        if !self.models() {
            if matches!(self.kind, Dialog::Manage)
                && let Some(selected) = previous.snapshot.installed.get(self.list.selected)
            {
                let items = &catalog.snapshot.installed;
                self.list.update(items.len(), self.body.height);
                self.list.select(
                    items
                        .iter()
                        .position(|item| item.name() == selected.name())
                        .unwrap_or(0),
                );
            }
            return;
        }
        let selected = self
            .visible
            .get(self.list.selected)
            .and_then(|row| previous.snapshot.models.get(row.index));
        if matches!(self.kind, Dialog::Models) {
            self.group_models(catalog);
        } else {
            self.flat_models(catalog);
        }
        self.list.update(self.visible.len(), self.body.height);
        if let Some(selected) = selected
            && let Some(index) = self.visible.iter().position(|row| {
                !row.heading && catalog.snapshot.models[row.index].id == selected.id
            })
        {
            self.list.select(index);
        } else {
            self.list
                .select(self.visible.iter().position(|r| !r.heading).unwrap_or(0));
        }
    }

    pub(super) fn layout_models(&mut self, input: Rect, catalog: &Catalog) {
        if self.visible.is_empty() {
            self.group_models(catalog);
        }
        let mut width = 30;
        for row in &self.visible {
            let model = &catalog.snapshot.models[row.index];
            if row.heading {
                width = width.max(provider_label(&model.provider).width() + 6);
                continue;
            }
            let status = if model.available {
                0
            } else {
                UNAVAILABLE.width() + 1
            };
            width = width.max(model.id.name.width() + model.id.source.width() + 12 + status);
        }
        let bottom = input.y.saturating_sub(1);
        let height = (self.visible.len() + 2).clamp(4, 18) as u16;
        let height = height.min(bottom);
        let width = width.min(usize::from(input.width.saturating_sub(2))) as u16;
        self.area = Rect::new(input.x + 1, bottom - height, width, height);
    }

    pub(super) fn draw_quick_models(&mut self, frame: &mut Frame, catalog: &Catalog) {
        let area = self.body;
        self.list.update(self.visible.len(), area.height);
        if self.visible.is_empty() {
            frame.render_widget(Span::styled("No models", fg(GOLD)), area);
            return;
        }
        if self.heading(self.list.selected) {
            self.list.step(1);
        }
        draw_list(frame, area, &mut self.list, self.visible.len(), |i| {
            let row = &self.visible[i];
            let model = &catalog.snapshot.models[row.index];
            if row.heading {
                let label = fit(
                    provider_label(&model.provider),
                    usize::from(area.width.saturating_sub(2)),
                );
                Line::styled(label, fg(SKY).bold())
            } else {
                checkbox(
                    area.width,
                    &model.id.name,
                    model.enabled,
                    model.available,
                    &model.id.source,
                )
            }
        });
    }

    fn flat_models(&mut self, catalog: &Catalog) {
        let source = match &self.kind {
            Dialog::Module(name) => Some(name),
            _ => None,
        };
        let models = &catalog.snapshot.models;
        self.visible = models
            .iter()
            .enumerate()
            .filter(|(_, model)| source.is_none_or(|id| id.as_str() == model.id.source))
            .map(|(i, _)| Row::item(i))
            .collect();
    }

    pub(super) fn draw_models(&mut self, frame: &mut Frame, catalog: &Catalog) {
        self.flat_models(catalog);
        let models = &catalog.snapshot.models;
        let single = matches!(self.kind, Dialog::Module(_));
        if self.visible.is_empty() {
            self.list.update(0, self.body.height);
            frame.render_widget(Span::styled("No models", fg(GOLD)), self.body);
            return;
        }
        let height = if self.body.height >= 6 {
            self.body
                .height
                .saturating_sub(self.visible.len().min(usize::from(self.body.height)) as u16)
                .max(3)
        } else {
            0
        };
        self.body.height -= height;
        let area = self.body;
        draw_list(frame, area, &mut self.list, self.visible.len(), |i| {
            let model = &models[self.visible[i].index];
            let name = if single {
                model.id.name.clone()
            } else {
                model_name(&model.id.source, &model.id.name)
            };
            checkbox(
                area.width,
                &name,
                model.enabled,
                model.available,
                provider_label(&model.provider),
            )
        });
        if height == 0 {
            return;
        }
        let model = &models[self.visible[self.list.selected].index];
        let preview = Rect::new(area.x, area.bottom() + 1, area.width, height - 1);
        let mut text = Vec::new();
        if let Some(window) = &model.context_window {
            text.push(Line::styled(format!("Context {}", clean(window)), fg(SKY)));
        }
        if let Some(reason) = &model.unavailable_reason {
            text.push(Line::styled(clean(reason), fg(RED)));
        }
        if !model.description.is_empty() {
            text.push(Line::styled(clean(&model.description), fg(MUTED)));
        }
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), preview);
    }
}
