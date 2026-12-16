use super::Action;
use super::arguments::{redact, visible_text};
use super::keys::scroll;
use super::layout::{centered, inset};
use super::text::Document;
use super::theme::{GOLD, MINT, MUTED, PANEL, SKY, TEXT, fg};
use super::transcript::Pane;
use super::widgets::Buttons;
use crate::backend::{Approval, ApprovalId, Current, Request};
use agent::tools::ToolId;
use agent::tree::SpawnTarget;
use ai::Content;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
use std::collections::HashSet;
use std::sync::Arc;
use tools::BUILTIN_SOURCE;

#[derive(Default)]
pub(super) struct Approvals {
    active: Option<Review>,
    deferred: HashSet<ApprovalId>,
}

struct Review {
    request: Arc<Approval>,
    buttons: Buttons<2>,
    pane: Pane,
    submitted: bool,
}

impl Approvals {
    pub fn visible(&self) -> bool {
        self.active.is_some()
    }

    pub fn sync(&mut self, pending: &[Arc<Approval>]) -> bool {
        let exists = |id: &ApprovalId| pending.iter().any(|p| &p.id == id);
        self.deferred.retain(exists);
        if self.active.as_ref().is_some_and(|r| exists(&r.request.id)) {
            return false;
        }
        let was_open = self.active.is_some();
        self.active = pending
            .iter()
            .find(|p| !self.deferred.contains(&p.id))
            .map(|request| Review {
                request: Arc::clone(request),
                buttons: Buttons::new(["允许本次", "拒绝"]),
                pane: Pane::default(),
                submitted: false,
            });
        was_open || self.visible()
    }

    pub fn reopen(&mut self, pending: &[Arc<Approval>]) {
        self.deferred.clear();
        self.sync(pending);
    }

    pub fn retry(&mut self) {
        if let Some(review) = &mut self.active
            && review.submitted
        {
            review.submitted = false;
            review.buttons = Buttons::new(["允许本次", "拒绝"]);
        }
    }

    pub fn event(&mut self, event: Event, pending: &[Arc<Approval>]) -> Action {
        let Some(review) = &mut self.active else {
            return Action::None;
        };
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    return Action::Quit;
                }
                if key.code == KeyCode::Esc {
                    self.deferred.insert(review.request.id.clone());
                    self.active = None;
                    self.sync(pending);
                } else if !review.submitted {
                    scroll(&mut review.pane.scroll, key.code);
                    if key.kind == KeyEventKind::Press
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
                        && let Some(index) = review.buttons.key(key.code)
                    {
                        review.submitted = true;
                        return Action::Request(Request::Decide {
                            id: review.request.id.clone(),
                            allow: index == 0,
                        });
                    }
                }
            }
            Event::Mouse(mouse) if !review.submitted => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    review.buttons.click(Position::new(mouse.column, mouse.row));
                }
                MouseEventKind::ScrollUp => review.pane.scroll.move_by(-3),
                MouseEventKind::ScrollDown => review.pane.scroll.move_by(3),
                _ => (),
            },
            _ => (),
        }
        Action::None
    }

    pub fn draw(&mut self, frame: &mut Frame, current: &Current) {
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
        let area = centered(frame.area(), 84, 24);
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .style(fg(TEXT).bg(PANEL))
                .border_style(fg(GOLD))
                .title(Span::styled(
                    format!(" 待审批  {index} / {count} "),
                    fg(GOLD).bold(),
                )),
            area,
        );
        let inner = inset(area, if area.width >= 40 { 3 } else { 1 }, 1);
        let body = Rect {
            height: inner.height.saturating_sub(3),
            ..inner
        };
        let width = body.width.saturating_sub(1);
        if review.pane.doc.width() != usize::from(width) {
            review.pane.doc = details(item, width);
        }
        review.pane.draw(frame, body);
        let buttons = Rect::new(inner.x, inner.bottom() - 2, inner.width, 1);
        review.buttons.draw(frame, buttons);
        let hint = if review.submitted {
            "正在提交决定…"
        } else if inner.width < 40 {
            "← →  Enter  Esc"
        } else {
            "← → 选择   Enter 确认   Esc 稍后   ↑ ↓ 滚动"
        };
        frame.render_widget(
            Line::styled(hint, fg(MUTED)).centered(),
            Rect {
                y: buttons.y + 1,
                ..buttons
            },
        );
    }
}

fn details(item: &Approval, width: u16) -> Document {
    let mut doc = Document::new(width);
    let mut field = |label: &str, value: &str| {
        doc.push(Line::from(vec![
            Span::styled(format!("{label}  "), fg(SKY)),
            Span::styled(value, fg(TEXT)),
        ]));
    };
    field("会话", &item.id.session);
    let path = item
        .path
        .iter()
        .enumerate()
        .map(|(index, id)| {
            let kind = if index == 0 { "主模型" } else { "子模型" };
            format!("#{id} {kind}")
        })
        .collect::<Vec<_>>()
        .join(" → ");
    field("发起路径", &path);
    if let Some(model) = &item.model {
        field("发起模型", &format!("{}/{}", model.source, model.name));
    }
    let spawn = &item.spawn;
    let mode = if spawn.is_detached() {
        "后台"
    } else {
        "同步"
    };
    let inherit = if spawn.options.fork {
        " · 继承历史"
    } else {
        ""
    };
    field("执行节点", &format!("#{} · {mode}{inherit}", item.id.node));
    field("调用 ID", &item.id.call_id);
    if let Some(id) = ToolId::from_full_name(spawn.tool()) {
        if !spawn.is_call() {
            field("目标模型", &format!("{}/{}", id.source, id.tool_name));
        } else {
            let name = format!("{}/{}", id.server_name, id.tool_name);
            if id.source == BUILTIN_SOURCE {
                field("工具", &name);
                match name.as_str() {
                    "mods/write_rule" => {
                        field("影响范围", "修改共享模型规则，影响使用该模型的所有话题")
                    }
                    "mods/update" => field("影响范围", "修改共享文件，影响使用该 Mod 的所有话题"),
                    "mods/install" => field("影响范围", "写入共享 Mod 目录"),
                    _ if id.server_name == "topic" => field("作用范围", "当前话题"),
                    _ => (),
                }
            } else {
                field("工具", &format!("{}/{name}", id.source));
            }
        }
    } else {
        field(
            if spawn.is_call() {
                "工具"
            } else {
                "目标模型"
            },
            spawn.tool(),
        );
    }
    doc.push("");
    doc.raw("调用参数", fg(MINT).bold());
    match &spawn.target {
        SpawnTarget::Tool {
            params: Some(value),
            ..
        } => {
            let mut value = value.clone();
            redact(&mut value);
            doc.raw(&format!("{value:#}"), fg(TEXT));
        }
        SpawnTarget::Tool { params: None, .. } => doc.raw("无", fg(MUTED)),
        SpawnTarget::Model { input, .. } => {
            for part in input {
                match part {
                    Content::Text { content } => doc.raw(&visible_text(content), fg(TEXT)),
                    Content::Image { .. } => doc.raw("图片", fg(MUTED)),
                    Content::File { source, .. } => doc.raw(
                        &visible_text(source.as_deref().unwrap_or("附件")),
                        fg(MUTED),
                    ),
                    Content::Audio { .. } => doc.raw("音频", fg(MUTED)),
                    _ => doc.raw("其他内容", fg(MUTED)),
                }
            }
        }
    }
    doc
}
