use super::App;
use super::dialog::Dialog;
use super::layout::{Screen, centered, fit, inset, session_label};
use super::logs;
use super::sidebar::status;
use super::theme::{BG, GOLD, IRIS, LINE, MINT, MUTED, PANEL, SKY, SURFACE, TEXT, fg};
use super::transcript::DisplayOptions;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
use unicode_width::UnicodeWidthStr;

impl App {
    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        frame.render_widget(Block::new().style(fg(TEXT).bg(BG)), area);
        if area.width < 20 || area.height < 6 {
            self.screen = Screen::default();
            frame.render_widget(Span::styled("请放大终端", fg(GOLD)), area);
            return;
        }
        let (left, sidebar, log_bar) = Screen::split(area, self.sidebar.visible);
        let rows = self.editor.layout(left.width.saturating_sub(5));
        let commands = if self.popup.is_none() || self.draft.is_some() {
            self.editor.commands().len()
        } else {
            0
        };
        self.screen = Screen::new(left, sidebar, log_bar, rows, commands);
        self.header(frame);
        if !self.screen.main.is_empty() {
            self.usage.draw(frame, &mut self.screen);
            self.content(frame);
        }
        self.sidebar.draw(frame, self.screen.sidebar);
        if self.popup.is_none() || self.draft.is_none() {
            self.composer(frame);
        }
        logs::bar(frame, self.screen.logs, &self.logs);
        if let Some(popup) = &mut self.popup {
            popup.draw(
                frame,
                &self.current,
                &self.catalog,
                DisplayOptions {
                    details: self.details,
                    reasoning: &self.reasoning,
                },
                &self.logs,
                &self.usage,
            );
            if let Some(notice) = self.notice.as_ref() {
                popup.feedback(frame, notice);
            }
            if self.draft.is_some() {
                self.composer(frame);
            }
        }
        if let Some(panel) = &mut self.management {
            panel.draw(frame);
        }
        self.approvals.draw(frame, &self.current);
    }

    fn header(&self, frame: &mut Frame) {
        let area = self.screen.header;
        let view = &self.current.view;
        let (phase, color) = view
            .root()
            .map_or(("○ 就绪", MINT), |node| status(node.phase()));
        let name = self
            .catalog
            .snapshot
            .work_directory
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("/");
        let session = session_label(&self.current.id);
        let mut tag = phase.to_owned();
        if !self.current.busy.is_empty() {
            tag.push_str(&format!(" · {} 活跃", self.current.busy.len()));
        }
        let extra = if area.width >= 46 {
            format!("  /  {session}")
        } else {
            String::new()
        };
        let room = usize::from(area.width).saturating_sub(tag.width() + extra.width() + 13);
        let path = fit(name, room);
        let gap = " ".repeat(
            usize::from(area.width).saturating_sub(path.width() + extra.width() + tag.width() + 13),
        );
        let title = Line::from(vec![
            Span::styled(" ◆ Windai ", fg(BG).bg(MINT).bold()),
            Span::styled(format!("  {path}"), fg(TEXT).bold()),
            Span::styled(extra, fg(MUTED)),
            Span::raw(gap),
            Span::styled(format!("{tag} "), fg(color)),
        ]);
        frame.render_widget(title.style(Style::new().bg(PANEL)), area);
    }

    fn content(&mut self, frame: &mut Frame) {
        let area = self.screen.main;
        let view = &self.current.view;
        if let Some(node) = view.root() {
            self.main.sync(
                area,
                node,
                view.live.get(&node.id()),
                DisplayOptions {
                    details: self.details,
                    reasoning: &self.reasoning,
                },
            );
            self.main.pane.draw(frame, area);
        } else {
            let ready = self.catalog.usable_llms();
            let (hint, color) = if ready > 0 {
                (format!("{ready} 个可用模型"), SKY)
            } else if self.catalog.installed.is_empty() {
                ("尚未加载 Mod  ·  /init 配置模型".into(), GOLD)
            } else {
                ("暂无可用模型  ·  /mods 管理模型".into(), GOLD)
            };
            let welcome = centered(area, area.width, 8);
            let lines = [
                Line::styled("  ◇ ── ◇ ── ◆  ", fg(IRIS)),
                Line::styled("W I N D A I", fg(MINT).bold()),
                Line::default(),
                Line::styled(hint, fg(color)),
                Line::default(),
                Line::from(vec![
                    Span::styled("/new", fg(TEXT)),
                    Span::styled(" 新建    ", fg(MUTED)),
                    Span::styled("/resume", fg(TEXT)),
                    Span::styled(" 继续", fg(MUTED)),
                ]),
                Line::styled("/help 帮助    /mods 管理模型", fg(MUTED)),
            ];
            for (row, line) in welcome.rows().zip(lines) {
                frame.render_widget(line.centered(), row);
            }
        }
    }

    fn composer(&mut self, frame: &mut Frame) {
        let focused = self.management.is_none() && !self.approvals.visible()
            && (self.draft.is_some()
                || !self.popup.as_ref().is_some_and(|popup| matches!(popup.kind, Dialog::Sessions(_))));
        if self.draft.is_some() {
            frame.render_widget(Clear, self.screen.input_box);
        }
        let color = if focused { MINT } else { LINE };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(fg(color))
            .style(Style::new().bg(PANEL));
        if self.popup.is_none() || self.draft.is_some() {
            let feedback = if let Some(notice) = self.notice.as_ref() {
                Some((notice.text.as_str(), notice.color))
            } else if !self.current.approvals.is_empty() {
                Some(("待审批", GOLD))
            } else {
                None
            };
            if let Some((message, color)) = feedback {
                let text = fit(
                    message,
                    self.screen.input_box.width.saturating_sub(6).into(),
                );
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
        let levels = self.editor.level_argument().is_some();
        let title = if levels {
            format!(" 日志等级 · 当前 {} ", self.logs.level)
        } else {
            format!(" 指令 {}/{} ", self.editor.choice + 1, commands.len())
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
        let width = if levels {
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
            let (hint, shortcut) = command.description(self.popup.is_some());
            let label = format!("{prefix} {:<width$} ", command.name());
            let room = usize::from(row.width).saturating_sub(label.width() + 1);
            let shortcut = fit(shortcut, room);
            let remaining = room.saturating_sub(shortcut.width());
            let hint = if remaining > 4 {
                fit(hint, remaining - 1)
            } else {
                String::new()
            };
            let gap = " ".repeat(remaining.saturating_sub(hint.width()));
            let line = Line::from(vec![
                Span::styled(label, fg(if selected { MINT } else { SKY }).bold()),
                Span::styled(hint, fg(if selected { TEXT } else { MUTED })),
                Span::raw(gap),
                Span::styled(shortcut, fg(if selected { MINT } else { MUTED })),
                Span::raw(" "),
            ]);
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
