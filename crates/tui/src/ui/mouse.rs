use super::dialog::Dialog;
use super::layout::inset;
use super::scroll::Scroll;
use super::text::Document;
use super::{Action, App};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use std::ops::Range;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Area {
    Main,
    Input,
    Layer(usize),
    Popup,
}

enum Drag {
    Divider(usize),
    Bar(Area, usize),
    Text(Area, Range<usize>),
}

#[derive(Default)]
pub(super) struct Mouse {
    drag: Option<Drag>,
    position: Position,
    last: Option<(Position, Instant)>,
    clicks: u8,
}

impl Mouse {
    fn down(&mut self, p: Position) {
        self.drag = None;
        self.clicks = if self
            .last
            .is_some_and(|(last, at)| last == p && at.elapsed() < Duration::from_millis(400))
        {
            self.clicks % 3 + 1
        } else {
            1
        };
        self.last = Some((p, Instant::now()));
    }
}

impl App {
    fn area(&self, target: Area) -> Rect {
        match target {
            Area::Main => self.screen.main,
            Area::Layer(i) => self.sidebar.layers[i].area,
            Area::Input => self.screen.input,
            Area::Popup => self.popup.as_ref().map_or(Rect::ZERO, |p| p.body),
        }
    }

    fn scroll(&mut self, target: Area) -> Option<&mut Scroll> {
        match target {
            Area::Main => Some(&mut self.main.pane.scroll),
            Area::Layer(i) => Some(&mut self.sidebar.layers[i].list.scroll),
            Area::Input => Some(&mut self.editor.scroll),
            Area::Popup => Some(self.popup.as_mut()?.scroll()),
        }
    }

    fn hit(&self, target: Area) -> Option<Range<usize>> {
        let (doc, top): (&Document, usize) = match target {
            Area::Input => (&self.editor.doc, self.editor.scroll.top),
            Area::Main => (&self.main.pane.doc, self.main.pane.scroll.top),
            Area::Popup => {
                let pane = &self.popup.as_ref()?.transcript.pane;
                (&pane.doc, pane.scroll.top)
            }
            _ => return None,
        };
        let rect = self.area(target);
        let pos = self.mouse.position;
        let y = pos
            .y
            .saturating_sub(rect.y)
            .min(rect.height.saturating_sub(1));
        let x = pos
            .x
            .saturating_sub(rect.x)
            .min(rect.width.saturating_sub(1));
        let unit = doc.hit(top + usize::from(y), x.into());
        Some(match self.mouse.clicks {
            2 => doc.word(unit.start),
            3 => doc.logical_line(unit.start),
            _ => unit,
        })
    }

    fn select(&mut self, target: Area, anchor: Range<usize>, tip: Range<usize>) {
        let range = anchor.start.min(tip.start)..anchor.end.max(tip.end);
        match target {
            Area::Input if tip.start < anchor.start => self.editor.select(range.end, range.start),
            Area::Input => self.editor.select(range.start, range.end),
            Area::Main => {
                self.main.pane.scroll.follow = false;
                self.main.pane.selection = Some(range);
            }
            Area::Popup => {
                if let Some(popup) = &mut self.popup {
                    popup.transcript.pane.scroll.follow = false;
                    popup.transcript.pane.selection = Some(range);
                }
            }
            _ => (),
        }
    }

    fn start_text(&mut self, target: Area) {
        if let Some(hit) = self.hit(target) {
            if self.mouse.clicks > 1 {
                self.select(target, hit.clone(), hit.clone());
            } else if target == Area::Input {
                self.editor.select(hit.start, hit.start);
            }
            self.mouse.drag = Some(Drag::Text(target, hit));
        }
    }

    fn grab(&mut self, target: Area, pos: Position) -> bool {
        let area = self.area(target);
        if pos.x == area.right().saturating_sub(1)
            && let Some(scroll) = self.scroll(target)
            && let Some(grip) = scroll.grab(pos.y.saturating_sub(area.y).into())
        {
            self.mouse.drag = Some(Drag::Bar(target, grip));
            return true;
        }
        false
    }

    fn click(&mut self, pos: Position) -> Action {
        self.mouse.down(pos);
        if self.screen.menu.contains(pos) {
            let menu = inset(self.screen.menu, 1, 1);
            if menu.contains(pos) {
                self.editor.choice = self
                    .editor
                    .menu_start(menu.height, self.editor.commands().len())
                    + usize::from(pos.y - menu.y);
                return self.submit();
            }
            return Action::None;
        }
        if self.draft.is_some() {
            self.restore_draft();
            return Action::None;
        }
        if let Some(popup) = self.popup.as_mut() {
            if !popup.area.contains(pos)
                || (pos.y == popup.area.y && pos.x >= popup.area.right().saturating_sub(4))
            {
                self.popup = None;
            } else if let Some(i) = popup.tabs.iter().position(|r| r.contains(pos)) {
                popup.set_tab(i);
            } else if popup.body.contains(pos) {
                popup.transcript.pane.selection = None;
                if self.grab(Area::Popup, pos) {
                    return Action::None;
                }
                if let Some(popup) = &mut self.popup
                    && popup.is_list()
                {
                    if let Some(index) = popup.list.hit(pos.y - popup.body.y)
                        && !popup.heading(index)
                    {
                        popup.list.select(index);
                        return self.popup_action();
                    }
                } else {
                    if let Some(popup) = &mut self.popup {
                        if matches!(popup.kind, Dialog::Logs(_)) {
                            popup.scroll().follow = false;
                        } else if matches!(popup.kind, Dialog::Node(_)) {
                            let row = popup.transcript.pane.scroll.top
                                + usize::from(pos.y - popup.body.y);
                            if popup
                                .transcript
                                .toggle_reasoning(&mut self.reasoning, Some(row))
                                || popup.transcript.toggle_tool_at(row)
                            {
                                return Action::None;
                            }
                        }
                    }
                    self.start_text(Area::Popup);
                }
            }
            return Action::None;
        }
        self.main.pane.selection = None;
        if self.screen.models.contains(pos) {
            self.open(Dialog::Models);
        } else if self.screen.usage.contains(pos) {
            self.open(Dialog::Usage);
        } else if self.screen.input_box.contains(pos) {
            if self.screen.input.contains(pos) && !self.grab(Area::Input, pos) {
                self.start_text(Area::Input);
            }
        } else if self.screen.sidebar.contains(pos) {
            if self.sidebar.tool_switch().contains(pos) {
                self.sidebar.toggle_tools(&self.current.view);
            } else if let Some(i) = self
                .sidebar
                .stack
                .dividers
                .iter()
                .position(|r| r.contains(pos))
            {
                self.mouse.drag = Some(Drag::Divider(i));
            } else if let Some(i) = self
                .sidebar
                .layers
                .iter()
                .position(|layer| layer.area.contains(pos))
            {
                if self.grab(Area::Layer(i), pos) {
                    return Action::None;
                }
                let layer = &mut self.sidebar.layers[i];
                if let Some(index) = layer.list.hit(pos.y - layer.area.y) {
                    layer.list.select(index);
                    self.activate(i);
                }
            }
        } else if self.screen.main.contains(pos) {
            self.editor.clear_selection();
            let row = self.main.pane.scroll.top + usize::from(pos.y - self.screen.main.y);
            if !self.grab(Area::Main, pos)
                && !self.main.toggle_reasoning(&mut self.reasoning, Some(row))
                && !self.main.toggle_tool_at(row)
            {
                self.start_text(Area::Main);
            }
        }
        Action::None
    }

    pub(super) fn auto_scroll(&mut self) -> bool {
        let Some(Drag::Text(target, _)) = self.mouse.drag else {
            return false;
        };
        let area = self.area(target);
        let pos = self.mouse.position;
        let by = if pos.y < area.y {
            -1
        } else if pos.y >= area.bottom() {
            1
        } else {
            return false;
        };
        if let Some(scroll) = self.scroll(target) {
            scroll.move_by(by);
            self.drag();
            return true;
        }
        false
    }

    fn drag(&mut self) {
        let pos = self.mouse.position;
        match self.mouse.drag {
            Some(Drag::Divider(i)) => self.sidebar.stack.drag(i, pos.y),
            Some(Drag::Bar(target, grip)) => {
                let row = pos.y.saturating_sub(self.area(target).y);
                if let Some(scroll) = self.scroll(target) {
                    scroll.drag(row.into(), grip);
                }
            }
            Some(Drag::Text(target, ref anchor)) => {
                if let Some(tip) = self.hit(target) {
                    self.select(target, anchor.clone(), tip);
                }
            }
            None => (),
        }
    }

    fn wheel(&mut self, pos: Position, by: isize) {
        if self.screen.menu.contains(pos) {
            self.editor.choose(by.signum());
        } else if let Some(popup) = &mut self.popup {
            if popup.area.contains(pos) {
                popup.scroll().move_by(by);
            }
        } else if self.screen.input_box.contains(pos) {
            self.editor.scroll.move_by(by);
        } else if self.screen.sidebar.contains(pos) {
            if let Some(i) = self
                .sidebar
                .stack
                .panels
                .iter()
                .position(|r| r.contains(pos))
            {
                self.sidebar.layers[i].list.scroll.move_by(by);
            }
        } else if self.screen.main.contains(pos) {
            self.main.pane.scroll.move_by(by);
        }
    }

    pub(super) fn mouse(&mut self, event: MouseEvent) -> Action {
        let pos = Position::new(event.column, event.row);
        self.mouse.position = pos;
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => return self.click(pos),
            MouseEventKind::Drag(MouseButton::Left) => self.drag(),
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(Drag::Text(..)) = self.mouse.drag.take() {
                    return self.copy();
                }
            }
            MouseEventKind::ScrollUp => self.wheel(pos, -3),
            MouseEventKind::ScrollDown => self.wheel(pos, 3),
            _ => (),
        }
        Action::None
    }
}
