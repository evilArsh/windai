use super::App;
use super::command::Command;
use super::dialog::Dialog;
use super::layout::{Screen, centered, fit, inset};
use super::theme::{BG, GOLD, LINE, MINT, MUTED, PANEL, SKY, SURFACE, TEXT, fg};
use super::transcript::DisplayOptions;
use super::usage;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

impl App {
    pub fn draw(&mut self, frame: &mut Frame) {
        self.draw_at(frame, Instant::now());
    }

    pub(super) fn draw_at(&mut self, frame: &mut Frame, now: Instant) {
        let area = frame.area();
        frame.render_widget(Block::new().style(fg(TEXT).bg(BG)), area);
        if area.width < 20 || area.height < 6 {
            self.screen = Screen::default();
            self.approvals.hide();
            frame.render_widget(Span::styled("Terminal too small", fg(GOLD)), area);
            return;
        }
        let (left, sidebar) = Screen::split(area, self.sidebar.visible);
        let rows = self.editor.layout(left.width.saturating_sub(5));
        let commands = if self.popup.is_none() || self.draft.is_some() {
            self.editor.commands().len()
        } else {
            0
        };
        let activity = self.activity.as_ref().filter(|_| {
            commands == 0
                && self.popup.is_none()
                && self.management.is_none()
                && !self.approvals.visible()
        });
        self.screen = Screen::new(left, sidebar, rows, commands, activity.is_some());
        if let Some(activity) = activity {
            activity.draw(frame, self.screen.activity);
        }
        if self.screen.menu.is_empty() {
            usage::draw(
                frame,
                &mut self.screen,
                self.usage,
                &self.current.view,
                &self.catalog,
                self.popup
                    .as_ref()
                    .is_some_and(|popup| matches!(popup.kind, Dialog::Models)),
            );
        }
        if !self.screen.main.is_empty() {
            self.content(frame);
        }
        self.sidebar.draw(frame, self.screen.sidebar);
        if self.popup.is_none() || self.draft.is_none() {
            self.composer(frame);
        }
        if let Some(popup) = &mut self.popup {
            popup.layout(area, self.screen.input_box, &self.catalog);
            popup.draw(
                frame,
                &self.current,
                &self.catalog,
                DisplayOptions {
                    details: self.details,
                    reasoning: &self.reasoning,
                },
                &self.logs,
            );
            if let Some(notice) = self.notice.as_ref()
                && !matches!(popup.kind, Dialog::Models)
            {
                popup.feedback(frame, notice);
            }
            if self.draft.is_some() {
                self.composer(frame);
            }
        }
        if let Some(panel) = &mut self.management
            && !self.approvals.visible()
        {
            panel.draw(frame);
        }
        self.approvals.draw(frame, &self.current, now);
    }

    fn content(&mut self, frame: &mut Frame) {
        let area = self.screen.main;
        let view = &self.current.view;
        if let Some(node) = view.root() {
            self.main.sync(
                area,
                node,
                view,
                DisplayOptions {
                    details: self.details,
                    reasoning: &self.reasoning,
                },
            );
            self.main.draw(frame, area);
        } else {
            let ready = self.catalog.usable_llms();
            let (status, color) = if ready > 0 {
                let noun = if ready == 1 { "model" } else { "models" };
                (format!("{ready} {noun} ready"), SKY)
            } else if self.catalog.snapshot.installed.is_empty() {
                ("No Mods installed".into(), GOLD)
            } else {
                ("No chat models".into(), GOLD)
            };
            frame.render_widget(
                Line::styled(status, fg(color)).centered(),
                centered(area, area.width, 1),
            );
        }
    }

    fn composer(&mut self, frame: &mut Frame) {
        let focused = !self.switching
            && self.management.is_none()
            && !self.approvals.visible()
            && (self.draft.is_some()
                || !self
                    .popup
                    .as_ref()
                    .is_some_and(|popup| matches!(popup.kind, Dialog::Sessions(_))));
        if self.draft.is_some() {
            frame.render_widget(Clear, self.screen.input_box);
        }
        let level = self.catalog.reason();
        let color = if focused { level.color() } else { LINE };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(fg(color))
            .style(Style::new().bg(PANEL));
        if self
            .popup
            .as_ref()
            .is_none_or(|p| matches!(p.kind, Dialog::Models))
            || self.draft.is_some()
        {
            let feedback = if self.switching {
                Some(("Switching session…", GOLD))
            } else if let Some(notice) = self.notice.as_ref() {
                Some((notice.text.as_str(), notice.color))
            } else if !self.current.approvals.is_empty() {
                Some(("Needs approval", GOLD))
            } else if self.catalog.configured_reason().is_none() {
                Some(("Unknown effort", GOLD))
            } else {
                None
            };
            if let Some((message, color)) = feedback {
                let room = self.screen.input_box.width.saturating_sub(4);
                let text = fit(message, usize::from(room));
                block = block.title_bottom(Span::styled(format!(" {text} "), fg(color)));
            }
        }
        frame.render_widget(block, self.screen.input_box);
        let input = self.screen.input;
        if !input.is_empty() {
            frame.render_widget(
                Span::styled("›", fg(MINT).bold()),
                Rect::new(input.x - 2, input.y, 1, 1),
            );
        }
        self.editor.draw(frame, input, focused);
        let menu = self.screen.menu;
        if menu.is_empty() {
            return;
        }
        let commands = self.editor.commands();
        let argument = self.editor.argument();
        let title = match argument {
            Some((Command::Efforts, _)) => format!(
                " Effort · {} ",
                self.catalog
                    .configured_reason()
                    .as_ref()
                    .map_or("unknown", super::Reason::label)
            ),
            Some((Command::LogLevel, _)) => format!(" Logs · {} ", self.logs.level),
            _ => format!(" Commands {}/{} ", self.editor.choice + 1, commands.len()),
        };
        frame.render_widget(Clear, menu);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(fg(LINE))
                .style(Style::new().bg(PANEL))
                .title(Span::styled(title, fg(SKY))),
            menu,
        );
        let menu = inset(menu, 1, 1);
        let start = self.editor.menu_start(menu.height, commands.len());
        let width = if argument.is_some() {
            17
        } else if menu.width < 30 {
            0
        } else {
            11
        };
        for (row, (i, command)) in menu
            .rows()
            .zip(commands.into_iter().enumerate().skip(start))
        {
            let selected = self.editor.choice == i;
            let prefix = if selected { "›" } else { " " };
            let color = match command {
                Command::SetReason(reason) => reason.color(),
                _ if selected => MINT,
                _ => SKY,
            };
            let (hint, shortcut) = command.description(self.popup.is_some());
            let mut label = format!("{prefix} {:<width$} ", command.name());
            let mut room = usize::from(row.width).saturating_sub(label.width() + 1);
            let shortcut = if shortcut.width() <= room {
                shortcut
            } else if let Some((first, _)) = shortcut.split_once(" / ") {
                first
            } else {
                label = format!("{} ", command.name());
                room = usize::from(row.width).saturating_sub(label.width());
                shortcut
            };
            let room = room.saturating_sub(shortcut.width());
            let hint = fit(hint, room.saturating_sub(usize::from(!shortcut.is_empty())));
            let gap = room.saturating_sub(hint.width());
            let mut line = Line::from(vec![
                Span::styled(label, fg(color).bold()),
                Span::styled(hint, fg(if selected { TEXT } else { MUTED })),
            ]);
            if !shortcut.is_empty() {
                line.push_span(Span::raw(" ".repeat(gap)));
                line.push_span(Span::styled(shortcut, fg(color)));
            }
            frame.render_widget(
                if selected {
                    line.style(Style::new().bg(SURFACE))
                } else {
                    line
                },
                row,
            );
        }
    }
}
