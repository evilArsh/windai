use super::{Dialog, Popup, draw_list};
use crate::backend::Catalog;
use crate::ui::layout::fit;
use crate::ui::text::clean;
use crate::ui::theme::{GOLD, MINT, MUTED, RED, SKY, TEXT, fg};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

fn checkbox(width: u16, name: &str, checked: bool, available: bool) -> Line<'static> {
    let (mark, color) = if checked {
        ("✓", MINT)
    } else {
        ("○", MUTED)
    };
    let status = if available { "" } else { "配置不可用" };
    let room = usize::from(width).saturating_sub(status.width() + 6);
    let name = fit(name, room);
    let mut line = Line::from(vec![
        Span::styled(format!(" {mark} "), fg(color)),
        Span::styled(name, fg(if checked { TEXT } else { MUTED })),
    ]);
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
        if catalog.installed.is_empty() {
            self.list.update(0, area.height);
            frame.render_widget(Span::styled("没有 Mod", fg(GOLD)), area);
            return;
        }
        draw_list(frame, area, &mut self.list, catalog.installed.len(), |i| {
            let name = &catalog.installed[i];
            checkbox(
                area.width,
                name,
                catalog.snapshot.enabled_mods.contains(name),
                true,
            )
        });
    }

    pub(super) fn draw_models(&mut self, frame: &mut Frame, catalog: &Catalog) {
        let source = match &self.kind {
            Dialog::Module(name) => Some(name),
            _ => None,
        };
        let models = &catalog.snapshot.models;
        self.visible = models
            .iter()
            .enumerate()
            .filter(|(_, model)| source.is_none_or(|name| name == &model.id.source))
            .map(|(i, _)| i)
            .collect();
        if self.visible.is_empty() {
            self.list.update(0, self.body.height);
            frame.render_widget(Span::styled("没有模型", fg(GOLD)), self.body);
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
            let model = &models[self.visible[i]];
            let name = if source.is_some() {
                model.id.name.clone()
            } else {
                format!("{}/{}", model.id.source, model.id.name)
            };
            checkbox(area.width, &name, model.enabled, model.available)
        });
        if height == 0 {
            return;
        }
        let model = &models[self.visible[self.list.selected]];
        let preview = Rect::new(area.x, area.bottom() + 1, area.width, height - 1);
        let mut text = Vec::new();
        if let Some(window) = &model.context_window {
            text.push(Line::styled(format!("上下文 {}", clean(window)), fg(SKY)));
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
