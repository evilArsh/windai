use super::keys::scroll;
use super::layout::{centered, inset};
use super::text::Document;
use super::theme::{GOLD, MINT, MUTED, PANEL, SKY, TEXT, fg};
use super::transcript::Pane;
use super::widgets::Buttons;
use super::{Action, model_name};
use crate::backend::{Approval, ApprovalId, Current, Request};
use agent::tools::ToolId;
use ai::Content;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tools::BUILTIN_SOURCE;

const DECISIONS: [&str; 2] = ["Allow once", "Deny"];

#[derive(Default)]
pub(super) struct Approvals {
    active: Option<Review>,
}

struct Review {
    request: Arc<Approval>,
    buttons: Buttons<2>,
    pane: Pane,
    submitted: bool,
    opened: Instant,
    animating: bool,
    visible: bool,
    error: Option<String>,
}

impl Approvals {
    pub fn visible(&self) -> bool {
        self.active.is_some()
    }

    pub fn sync(&mut self, pending: &[Arc<Approval>]) -> bool {
        let exists = |id: &ApprovalId| pending.iter().any(|p| &p.id == id);

        if self.active.as_ref().is_some_and(|r| exists(&r.request.id)) {
            return false;
        }
        let was_open = self.active.is_some();
        self.active = pending.first().map(|request| Review {
            request: Arc::clone(request),
            buttons: Buttons::new(DECISIONS, 1),
            opened: Instant::now(),
            animating: true,
            visible: false,
            error: None,
            pane: Pane::default(),
            submitted: false,
        });
        was_open || self.visible()
    }

    pub fn animating(&self) -> bool {
        self.active.as_ref().is_some_and(|r| r.animating)
    }

    pub fn hide(&mut self) {
        if let Some(review) = &mut self.active {
            review.visible = false;
            review.animating = false;
            review.buttons = Buttons::new(DECISIONS, 1);
        }
    }

    pub fn failed(&mut self, id: &ApprovalId, message: String) {
        if let Some(review) = &mut self.active
            && &review.request.id == id
            && review.submitted
        {
            review.submitted = false;
            review.buttons = Buttons::new(DECISIONS, 1);
            review.error = Some(message);
        }
    }

    pub fn event(&mut self, event: Event) -> Action {
        if matches!(event, Event::Resize(..)) {
            self.hide();
            return Action::None;
        }
        let Some(review) = &mut self.active else {
            return Action::None;
        };
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    return Action::Quit;
                }
                if review.visible && !review.submitted {
                    if key.code == KeyCode::Esc {
                        review.buttons = Buttons::new(DECISIONS, 1);
                        return Action::None;
                    }
                    scroll(&mut review.pane.scroll, key.code);
                    if key.kind == KeyEventKind::Press
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
                        && let Some(index) = review.buttons.key(key.code)
                    {
                        review.error = None;
                        review.submitted = true;
                        return Action::Request(Request::Decide {
                            id: review.request.id.clone(),
                            allow: index == 0,
                        });
                    }
                }
            }
            Event::Mouse(mouse) if review.visible && !review.submitted => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if !review.buttons.click(Position::new(mouse.column, mouse.row)) {
                        review.buttons = Buttons::new(DECISIONS, 1);
                    }
                }
                MouseEventKind::ScrollUp => review.pane.scroll.move_by(-3),
                MouseEventKind::ScrollDown => review.pane.scroll.move_by(3),
                _ => (),
            },
            _ => (),
        }
        Action::None
    }

    pub fn draw(&mut self, frame: &mut Frame, current: &Current, now: Instant) {
        let Some(review) = &mut self.active else {
            return;
        };
        let item = &review.request;
        let count = current.approvals.len();
        let index = current
            .approvals
            .iter()
            .position(|p| p.id == item.id)
            .unwrap_or(0)
            + 1;
        let mut area = centered(frame.area(), 84, 24);
        let margin = if area.width >= 40 { 3 } else { 1 };
        let content_width = area.width - 2 * margin;
        let width = content_width.saturating_sub(1);
        if review.pane.doc.width() != usize::from(width) {
            review.pane.doc = details(item, width);
        }
        let fixed = 3 + review.buttons.rows(content_width);
        area.height = area
            .height
            .min(review.pane.doc.len().min(24) as u16 + fixed);
        let duration = Duration::from_millis(180);
        let progress = (now.saturating_duration_since(review.opened).as_secs_f32()
            / duration.as_secs_f32())
        .min(1.0);
        review.animating = progress < 1.0;
        review.visible = !review.animating;
        let hidden = (f32::from(area.height - 3) * (1.0 - progress).powi(2)).ceil() as u16;
        area.height -= hidden;
        area.y = frame.area().bottom() - area.height;
        let strip = Rect {
            y: area.y,
            height: area.height,
            ..frame.area()
        };
        frame.render_widget(Clear, strip);
        frame.render_widget(Block::new().style(fg(TEXT).bg(super::theme::BG)), strip);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .style(fg(TEXT).bg(PANEL))
                .border_style(fg(GOLD))
                .title(Span::styled(
                    format!(" Approval {index}/{count} "),
                    fg(GOLD).bold(),
                )),
            area,
        );
        let inner = inset(area, margin, 1);
        let rows = review.buttons.rows(inner.width).min(inner.height);
        let buttons = Rect::new(inner.x, inner.bottom() - rows, inner.width, rows);
        let body = Rect {
            height: inner.height.saturating_sub(rows + 1),
            ..inner
        };
        review.pane.draw(frame, body);
        if let Some(error) = &review.error {
            let row = Rect::new(inner.x, buttons.y.saturating_sub(1), inner.width, 1);
            frame.render_widget(Line::styled(error.as_str(), fg(super::theme::RED)), row);
        }
        if review.submitted {
            frame.render_widget(Line::styled("Submitting…", fg(MUTED)).centered(), buttons);
        } else {
            review.buttons.draw(frame, buttons);
        }
    }
}

fn header(item: &Approval, width: u16, target_label: &str, target_name: &str) -> Document {
    let mut doc = Document::new(width);
    let mut field = |label: &str, value: &str| {
        doc.push(Line::from(vec![
            Span::styled(format!("{label}  "), fg(SKY)),
            Span::styled(value, fg(TEXT)),
        ]));
    };
    field("Session", &item.id.session);
    let path = item
        .path
        .iter()
        .enumerate()
        .map(|(index, id)| {
            let kind = if index == 0 { "Root" } else { "Child" };
            format!("#{id} {kind}")
        })
        .collect::<Vec<_>>()
        .join(" → ");
    field("Call path", &path);
    if let Some(model) = &item.model {
        field("Caller", &model_name(&model.source, &model.name));
    }
    let options = item.spawn.info.options;
    let mut node = format!("#{} · {}", item.id.node, options.mode);
    if options.fork {
        node.push_str(" · Inherits history");
    }
    field("Node", &node);
    field(target_label, target_name);
    doc.push("");
    doc.raw("Arguments", fg(MINT).bold());
    doc
}

fn tool_path(id: &ToolId) -> String {
    if id.source == BUILTIN_SOURCE {
        format!("{}/{}", id.server_name, id.tool_name)
    } else {
        format!("{}/{}/{}", id.source, id.server_name, id.tool_name)
    }
}

fn details(item: &Approval, width: u16) -> Document {
    let spawn = &item.spawn;
    let id = &spawn.info.tool;
    if !id.is_model() {
        let mut doc = header(item, width, "Tool", &tool_path(id));
        if let Some(value) = spawn.params() {
            doc.raw(&format!("{value:#}"), fg(TEXT));
        }
        return doc;
    }

    let name = model_name(&id.source, &id.tool_name);
    let mut doc = header(item, width, "Target model", &name);
    for part in &spawn.input.content {
        match part {
            Content::Text { content } => doc.raw(content, fg(TEXT)),
            Content::Image { .. } => doc.raw("Image", fg(MUTED)),
            Content::File { source, .. } => {
                doc.raw(source.as_deref().unwrap_or("Attachment"), fg(MUTED))
            }
            Content::Audio { .. } => doc.raw("Audio", fg(MUTED)),
            _ => doc.raw("Other content", fg(MUTED)),
        }
    }
    doc
}
