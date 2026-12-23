mod login;

use super::dialog::Dialog;
use super::input::Editor;
use super::layout::{centered, fit, inset};
use super::text::Document;
use super::theme::{GOLD, LINE, MINT, MUTED, PANEL, RED, TEXT, fg};
use super::widgets::Buttons;
use super::{Action, App, Reason, model_name};
use crate::backend::new_mod;
use crate::backend::{Catalog, EditReply, EditRequest, Request, Resource};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use login::Setup;
use module::{MOD_MANIFEST, ModFiles};
use module_models::ModelRule;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Clear};
use serde_json::json;
use utils::name::{is_file_component, is_name};

enum Target {
    Loading,
    Name,
    Login(Box<Setup>),
    Files(ModFiles),
    Rule(Box<RuleForm>),
    Disable(Resource),
}

struct RuleForm {
    original: ModelRule,
    rule: Field,
    sample: Field,
}

struct Field {
    path: String,
    input: Editor,
}

impl Field {
    fn new(path: &str, value: &str) -> Self {
        let mut input = Editor::default();
        input.value = value.to_owned();
        Self {
            path: path.to_owned(),
            input,
        }
    }
}

enum PreviewKind {
    Help,
    Confirm {
        buttons: Buttons<2>,
        request: Box<Request>,
    },
}

struct Preview {
    title: String,
    body: String,
    scroll: usize,
    kind: PreviewKind,
}

impl Preview {
    fn new(body: String, request: Request) -> Self {
        Self {
            title: "Confirm changes".into(),
            body,
            scroll: 0,
            kind: PreviewKind::Confirm {
                buttons: Buttons::new(["Confirm", "Back"], 1),
                request: Box::new(request),
            },
        }
    }
}

pub(super) struct Management {
    target: Target,
    fields: Vec<Field>,
    active: usize,
    filename: Option<Editor>,
    preview: Option<Preview>,
    waiting: bool,
    error: Option<String>,
}

fn pretty(value: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

impl Management {
    pub(super) fn confirming(&self) -> bool {
        matches!(
            self.preview.as_ref().map(|p| &p.kind),
            Some(PreviewKind::Confirm { .. })
        )
    }

    fn new(target: Target) -> Self {
        Self {
            fields: if matches!(target, Target::Name) {
                vec![Field::new("Mod name", "")]
            } else {
                Vec::new()
            },
            target,
            active: 0,
            filename: None,
            preview: None,
            waiting: false,
            error: None,
        }
    }

    pub(super) fn already_disabled(&self, catalog: &Catalog) -> bool {
        matches!(&self.target, Target::Disable(item) if !catalog.selected(item))
    }

    pub(super) fn disable(item: Resource) -> Self {
        let name = match &item {
            Resource::Mod(name) => name.clone(),
            Resource::Model(id) => model_name(&id.source, &id.name),
        };
        let body = format!("Disabling {name} leaves this topic without a chat model.");
        Self {
            preview: Some(Preview::new(body, Request::SetEnabled(item.clone(), false))),
            ..Self::new(Target::Disable(item))
        }
    }

    fn edit_files(&mut self, files: ModFiles) {
        self.fields = files
            .files
            .iter()
            .map(|(path, body)| Field::new(path, body))
            .collect();
        self.active = self
            .fields
            .iter()
            .position(|f| f.path == MOD_MANIFEST)
            .unwrap_or(0);
        self.target = Target::Files(files);
    }

    fn receive(&mut self, result: Result<EditReply, String>, catalog: &Catalog) {
        self.waiting = false;
        self.preview = None;
        self.error = None;
        match result {
            Err(error) => self.error = Some(error),
            Ok(EditReply::Help(page)) => {
                self.preview = Some(Preview {
                    title: page.title,
                    body: pretty(&page.content),
                    scroll: 0,
                    kind: PreviewKind::Help,
                });
            }
            Ok(EditReply::Files(files)) => self.edit_files(files),
            Ok(EditReply::Rule(rule)) => {
                self.target = Target::Rule(Box::new(RuleForm {
                    rule: Field::new("Rule JSON", &pretty(&rule.rule)),
                    sample: Field::new(
                        "Sample request JSON",
                        &pretty(
                            &json!({"model":rule.target.model, "messages":[], (Reason::KEY):catalog.snapshot.config.get(Reason::KEY).cloned().unwrap_or_else(|| catalog.reason().label().into()), "stream":true}),
                        ),
                    ),
                    original: rule,
                }));
            }
            Ok(EditReply::LoginPreview(files)) => {
                if let Target::Login(form) = &self.target {
                    self.preview = Some(Preview::new(
                        form.summary(),
                        Request::Edit(Box::new(EditRequest::SaveLogin(files))),
                    ));
                }
            }
            Ok(EditReply::Preview(report, files)) => {
                let body = format!(
                    "{}  v{}\n\nChanged files\n{}\n\nAffects all topics using this Mod.",
                    report.manifest.name,
                    report.manifest.version,
                    report.files.join("\n")
                );
                self.preview = Some(Preview::new(
                    body,
                    Request::Edit(Box::new(EditRequest::Save(files))),
                ));
            }
            Ok(EditReply::PreviewRule(report, change)) => {
                self.preview = Some(Preview::new(
                    format!(
                        "Affects all topics using this model.\n\nBefore\n{}\n\nAfter\n{}",
                        pretty(&report.before),
                        pretty(&report.after)
                    ),
                    Request::Edit(Box::new(EditRequest::SaveRule(change))),
                ));
            }
            Ok(EditReply::Saved | EditReply::EnableFailed(_)) => {}
        }
    }

    fn submit(&mut self, request: EditRequest) -> Action {
        self.waiting = true;
        self.error = None;
        Action::Request(Request::Edit(Box::new(request)))
    }

    fn operation(&mut self) -> Result<EditRequest, String> {
        match &self.target {
            Target::Name => Err("Mod name required".into()),
            Target::Login(form) => Ok(EditRequest::PreviewLogin(form.login()?)),
            Target::Files(original) => {
                let mut files = original.clone();
                files.files = self
                    .fields
                    .iter()
                    .filter(|field| {
                        original.revision.is_none()
                            || original.files.get(&field.path) != Some(&field.input.value)
                    })
                    .map(|field| (field.path.clone(), field.input.value.clone()))
                    .collect();
                if files.files.is_empty() {
                    return Err("No changes".into());
                }
                Ok(EditRequest::Preview(files))
            }
            Target::Rule(form) => {
                let mut change = form.original.clone();
                let mut invalid = |index, error: serde_json::Error| {
                    self.active = index;
                    error.to_string()
                };
                change.rule =
                    serde_json::from_str(&form.rule.input.value).map_err(|e| invalid(0, e))?;

                let body =
                    serde_json::from_str(&form.sample.input.value).map_err(|e| invalid(1, e))?;
                Ok(EditRequest::PreviewRule(change, body))
            }
            Target::Loading => Err("Loading…".into()),
            Target::Disable(_) => Err("Confirmation required".into()),
        }
    }

    fn preview_changes(&mut self) -> Action {
        match self.operation() {
            Ok(request) => self.submit(request),
            Err(message) => {
                self.error = Some(message);
                Action::None
            }
        }
    }

    fn field_count(&self) -> usize {
        if matches!(self.target, Target::Rule(_)) {
            2
        } else {
            self.fields.len()
        }
    }

    fn field(&mut self) -> &mut Field {
        match &mut self.target {
            Target::Rule(form) => {
                if self.active == 0 {
                    &mut form.rule
                } else {
                    &mut form.sample
                }
            }
            _ => &mut self.fields[self.active],
        }
    }

    fn input(&mut self) -> &mut Editor {
        match self.filename {
            Some(ref mut filename) => filename,
            None => &mut self.field().input,
        }
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(preview) = &mut self.preview {
            match key.code {
                KeyCode::Up => preview.scroll = preview.scroll.saturating_sub(1),
                KeyCode::Down => preview.scroll += 1,
                KeyCode::PageUp => preview.scroll = preview.scroll.saturating_sub(8),
                KeyCode::PageDown => preview.scroll += 8,
                _ => {
                    let PreviewKind::Confirm { buttons, .. } = &mut preview.kind else {
                        if matches!(key.code, KeyCode::Esc | KeyCode::F(1)) {
                            self.preview = None;
                        }
                        return Some(Action::None);
                    };
                    let action = buttons.key(key.code);
                    if action == Some(0) {
                        let PreviewKind::Confirm { request, .. } = self.preview.take()?.kind else {
                            unreachable!("expected a confirmation")
                        };
                        self.waiting = true;
                        return Some(Action::Request(*request));
                    }
                    if action == Some(1) || key.code == KeyCode::Esc {
                        if matches!(self.target, Target::Disable(_)) {
                            return None;
                        }
                        self.preview = None;
                    }
                }
            }
            return Some(Action::None);
        }
        self.error = None;
        if let Target::Login(form) = &mut self.target {
            if key.code == KeyCode::Esc {
                return None;
            }
            return Some(if form.key(key) {
                self.preview_changes()
            } else {
                Action::None
            });
        }
        match key.code {
            KeyCode::F(1) if self.filename.is_none() => {
                let spec = if matches!(self.target, Target::Rule(_)) {
                    EditRequest::Help(guide::RULE_GUIDE)
                } else {
                    EditRequest::Help(guide::MOD_GUIDE)
                };
                return Some(self.submit(spec));
            }
            KeyCode::Esc if self.filename.is_some() => self.filename = None,
            KeyCode::Esc => return None,
            KeyCode::Enter if self.filename.is_some() => {
                let name = self.input().value.trim().to_owned();
                if name.is_empty() || self.fields.iter().any(|f| f.path == name) {
                    self.error = Some("Empty path or file exists".into());
                } else {
                    self.fields.push(Field::new(&name, ""));
                    self.active = self.fields.len() - 1;
                    self.filename = None;
                }
            }
            KeyCode::Enter | KeyCode::Char('s')
                if matches!(self.target, Target::Name) && (key.code == KeyCode::Enter || ctrl) =>
            {
                let name = self.fields[0].input.value.trim();
                if is_name(name) && is_file_component(name) {
                    self.edit_files(new_mod(name.to_owned(), false));
                } else {
                    self.error = Some("Invalid Mod name".into());
                }
            }
            KeyCode::Char('s') if ctrl && self.filename.is_none() => {
                return Some(self.preview_changes());
            }
            KeyCode::Char('n') if ctrl && matches!(self.target, Target::Files(_)) => {
                self.filename = Some(Editor::default())
            }
            KeyCode::Tab | KeyCode::BackTab if self.filename.is_none() => {
                let step = if key.code == KeyCode::Tab {
                    1
                } else {
                    self.field_count() - 1
                };
                self.active = (self.active + step) % self.field_count();
            }
            KeyCode::Enter => self.input().insert("\n"),
            _ => self.input().key(key),
        }
        Some(Action::None)
    }

    fn event(&mut self, event: Event) -> Option<Action> {
        if self.waiting {
            return Some(Action::None);
        }
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => return self.key(key),
            Event::Paste(text) if self.preview.is_none() => {
                self.error = None;
                if let Target::Login(form) = &mut self.target {
                    form.paste(&text);
                } else {
                    self.input().insert(&text);
                }
            }
            Event::Mouse(mouse) => {
                let Some(preview) = &mut self.preview else {
                    if let Target::Login(form) = &mut self.target
                        && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    {
                        form.click(Position::new(mouse.column, mouse.row));
                    }
                    return Some(Action::None);
                };
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PreviewKind::Confirm { buttons, .. } = &mut preview.kind {
                            buttons.click(Position::new(mouse.column, mouse.row));
                        }
                    }
                    MouseEventKind::ScrollDown => preview.scroll += 3,
                    MouseEventKind::ScrollUp => preview.scroll = preview.scroll.saturating_sub(3),
                    _ => (),
                }
            }
            _ => (),
        }
        Some(Action::None)
    }

    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let screen = frame.area();
        let area = centered(
            screen,
            94,
            if matches!(self.target, Target::Name | Target::Loading) && self.preview.is_none() {
                9
            } else if matches!(self.target, Target::Login(_)) {
                14
            } else if matches!(self.target, Target::Disable(_)) {
                7
            } else {
                34
            },
        );
        let title = if let Some(preview) = &self.preview {
            preview.title.clone()
        } else if self.filename.is_some() {
            "Add file".into()
        } else {
            match &self.target {
                Target::Loading => "Loading config".into(),
                Target::Name => "New Mod".into(),
                Target::Login(_) => "Add a model".into(),
                Target::Files(files) => format!("Mod · {}", files.name),
                Target::Rule(rule) => {
                    let name =
                        model_name(&rule.original.target.source, &rule.original.target.model);
                    format!("Model rule · {name}")
                }
                Target::Disable(_) => return,
            }
        };
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(fg(LINE))
                .style(fg(TEXT).bg(PANEL))
                .title(Span::styled(format!(" {title} "), fg(MINT).bold())),
            area,
        );
        let inner = inset(area, if area.width < 32 { 1 } else { 2 }, 1);
        if inner.height < 3 || inner.width < 2 {
            return;
        }
        let footer = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        if let Some(preview) = &mut self.preview {
            let body = Rect {
                height: inner.height - 2,
                ..inner
            };
            let mut doc = Document::new(body.width);
            doc.raw(&preview.body, fg(TEXT));
            preview.scroll = preview
                .scroll
                .min(doc.len().saturating_sub(body.height as usize));
            doc.draw(frame, body, preview.scroll, None);
            if !self.waiting
                && let PreviewKind::Confirm { buttons, .. } = &mut preview.kind
            {
                buttons.draw(frame, footer);
            }
        } else if let Target::Login(form) = &mut self.target {
            form.draw(
                frame,
                Rect {
                    height: inner.height - u16::from(self.waiting || self.error.is_some()),
                    ..inner
                },
            );
        } else if self.field_count() != 0 {
            let label = if self.filename.is_some() {
                "Relative path".to_owned()
            } else if self.fields.len() == 1 {
                self.fields[0].path.clone()
            } else {
                format!(
                    "{} / {}   {}",
                    self.active + 1,
                    self.field_count(),
                    self.field().path
                )
            };
            frame.render_widget(
                Span::styled(fit(&label, inner.width.into()), fg(MUTED)),
                Rect { height: 1, ..inner },
            );
            let body = Rect {
                y: inner.y + 1,
                height: inner.height - 2,
                ..inner
            };
            let input = self.input();
            input.layout(body.width - 1);
            input.draw(frame, body, true);
        }
        if self.waiting {
            frame.render_widget(Span::styled("Working…", fg(GOLD)), footer);
        } else if let Some(error) = &self.error {
            frame.render_widget(
                Span::styled(fit(error, footer.width.into()), fg(RED)),
                footer,
            );
        }
    }
}

impl App {
    pub(super) fn start_management(&mut self, create: bool) -> Action {
        let mut editor = Management::new(if create {
            Target::Name
        } else {
            Target::Loading
        });
        let action = if create {
            Action::None
        } else {
            let Some(popup) = &self.popup else {
                return Action::None;
            };
            let selected = match popup.action(&self.catalog) {
                Some(Request::SetEnabled(item, _)) => item,
                _ if let Dialog::Module(name) = &popup.kind => Resource::Mod(name.clone()),
                _ => return Action::None,
            };
            editor.submit(match selected {
                Resource::Mod(name) => EditRequest::Read(name),
                Resource::Model(id) => EditRequest::Rule(id),
            })
        };
        self.management = Some(editor);
        self.notice = None;
        action
    }

    pub(super) fn edit_event(&mut self, event: Event) -> Action {
        let Some(editor) = &mut self.management else {
            return Action::None;
        };
        let action = editor.event(event);
        if action.is_none() || matches!(action, Some(Action::Request(Request::SetEnabled(_, _)))) {
            self.management = None;
        }
        action.unwrap_or(Action::None)
    }

    pub(super) fn edit_result(&mut self, result: Result<EditReply, String>) {
        let Some(editor) = &mut self.management else {
            return;
        };
        match result {
            Err(error) if matches!(editor.target, Target::Loading) => self.error(error),
            Ok(EditReply::Saved) => self.feedback("Saved", MINT),
            Ok(EditReply::EnableFailed(error)) => {
                self.error(format!("Saved. Activation failed · {error}"))
            }
            result => return editor.receive(result, &self.catalog),
        }
        self.management = None;
    }
}
