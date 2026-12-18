mod login;

use super::dialog::Dialog;
use super::input::Editor;
use super::layout::{centered, fit, inset};
use super::text::Document;
use super::theme::{GOLD, LINE, MINT, MUTED, PANEL, RED, TEXT, fg};
use super::widgets::Buttons;
use super::{Action, App, Reason};
use crate::backend::{Catalog, EditReply, EditRequest, Request, Resource};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use login::Setup;
use module::{ModFiles, ModelRule, valid_name};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Clear};
use serde_json::{Value, json};
use topic::{ModName, ModelKey, RuleExample};
use utils::name::is_file_component;

enum Target {
    Loading,
    Name,
    Login(Box<Setup>),
    Files(ModFiles),
    Rule(ModelRule),
    Disable(Resource),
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

struct Preview {
    body: String,
    scroll: usize,
    buttons: Option<Buttons<2>>,
    login_change: Option<ModFiles>,
}

impl Preview {
    fn new(body: String) -> Self {
        Self {
            body,
            scroll: 0,
            buttons: Some(Buttons::new(["Confirm", "Back"])),
            login_change: None,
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

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn new_mod(name: &str, enabled: bool) -> ModFiles {
    let mut manifest = json!({"name": name, "version": 1});
    if enabled {
        manifest["default_enabled"] = json!(true);
    }
    ModFiles {
        name: name.to_owned(),
        revision: None,
        files: [("mod.json".to_owned(), pretty(&manifest))].into(),
    }
}

impl Management {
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
            Resource::Model(id) => format!("{}/{}", id.source, id.name),
        };
        let body = format!("Disabling {name} leaves this topic without a chat model.");
        Self {
            preview: Some(Preview::new(body)),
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
            .position(|f| f.path == "mod.json")
            .unwrap_or(0);
        self.target = Target::Files(files);
    }

    fn receive(&mut self, result: Result<EditReply, String>, catalog: &Catalog) {
        self.waiting = false;
        self.preview = None;
        self.error = None;
        match result {
            Err(error) => self.error = Some(error),
            Ok(EditReply::Spec(spec)) => {
                self.preview = Some(Preview {
                    body: pretty(&spec),
                    scroll: 0,
                    buttons: None,
                    login_change: None,
                });
            }
            Ok(EditReply::Files(files)) => self.edit_files(files),
            Ok(EditReply::Rule(rule)) => {
                self.fields = vec![
                    Field::new(
                        "Rule JSON",
                        &pretty(rule.rule.as_ref().unwrap_or(&Value::Null)),
                    ),
                    Field::new(
                        "Sample request JSON",
                        &pretty(
                            &json!({"model":rule.model, "messages":[], (Reason::KEY):catalog.reason().label(), "stream":true}),
                        ),
                    ),
                ];
                self.target = Target::Rule(rule);
            }
            Ok(EditReply::LoginPreview(files)) => {
                if let Target::Login(form) = &self.target {
                    self.preview = Some(Preview {
                        login_change: Some(files),
                        ..Preview::new(form.summary())
                    });
                }
            }
            Ok(EditReply::Preview(report)) => {
                let mut body = format!(
                    "{}  v{}\n\nChanged files\n{}\n\nModels       {}\nChat models  {}\n\nAffects all topics using this Mod.",
                    report.info.name,
                    report.info.version,
                    report.files.join("\n"),
                    report.models.len(),
                    report.usable_llms.len()
                );
                if catalog.removes_last_llm(&Resource::Mod(report.info.name.clone()))
                    && !report.usable_llms.iter().any(|name| {
                        catalog
                            .snapshot
                            .models
                            .iter()
                            .find(|m| m.id.source == report.info.name && &m.id.name == name)
                            .is_none_or(|m| m.enabled)
                    })
                {
                    body.insert_str(0, "This topic will have no chat model.\n\n");
                }
                self.preview = Some(Preview::new(body));
            }
            Ok(EditReply::PreviewRule(report)) => {
                self.preview = Some(Preview::new(format!(
                    "Affects all topics using this model.\n\nBefore\n{}\n\nAfter\n{}",
                    pretty(&report.before),
                    pretty(&report.after)
                )));
            }
            Ok(EditReply::Saved | EditReply::EnableFailed(_)) => {}
        }
    }

    fn submit(&mut self, request: EditRequest) -> Action {
        self.waiting = true;
        self.error = None;
        Action::Request(Request::Edit(Box::new(request)))
    }

    fn operation(&mut self, save: bool) -> Result<EditRequest, String> {
        match &self.target {
            Target::Name => Err("Mod name required".into()),
            Target::Login(_) if save => self
                .preview
                .as_mut()
                .and_then(|preview| preview.login_change.take())
                .map(EditRequest::SaveLogin)
                .ok_or_else(|| "Preview the model before saving".to_owned()),
            Target::Login(form) => Ok(EditRequest::PreviewLogin(form.files()?)),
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
                Ok(if save {
                    EditRequest::Save(files)
                } else {
                    EditRequest::Preview(files)
                })
            }
            Target::Rule(original) => {
                let mut change = original.clone();
                let mut invalid = |index, error: serde_json::Error| {
                    self.active = index;
                    error.to_string()
                };
                change.rule =
                    serde_json::from_str(&self.fields[0].input.value).map_err(|e| invalid(0, e))?;
                if save {
                    return Ok(EditRequest::SaveRule(change));
                }
                let body =
                    serde_json::from_str(&self.fields[1].input.value).map_err(|e| invalid(1, e))?;
                Ok(EditRequest::PreviewRule(RuleExample { change, body }))
            }
            Target::Loading => Err("Loading…".into()),
            Target::Disable(_) => Err("Confirmation required".into()),
        }
    }

    fn apply(&mut self, save: bool) -> Action {
        match self.operation(save) {
            Ok(request) => self.submit(request),
            Err(message) => {
                self.error = Some(message);
                Action::None
            }
        }
    }

    fn input(&mut self) -> &mut Editor {
        self.filename
            .as_mut()
            .unwrap_or(&mut self.fields[self.active].input)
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
                    let Some(buttons) = &mut preview.buttons else {
                        if matches!(key.code, KeyCode::Esc | KeyCode::F(1)) {
                            self.preview = None;
                        }
                        return Some(Action::None);
                    };
                    let action = buttons.key(key.code);
                    if action == Some(0) {
                        if let Target::Disable(item) = &self.target {
                            return Some(Action::Request(Request::SetEnabled(item.clone(), false)));
                        }
                        return Some(self.apply(true));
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
                self.apply(false)
            } else {
                Action::None
            });
        }
        match key.code {
            KeyCode::F(1) if self.filename.is_none() => {
                let spec = if matches!(self.target, Target::Rule(_)) {
                    EditRequest::RuleSpec
                } else {
                    EditRequest::ModSpec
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
                if !valid_name(name) || !is_file_component(name) {
                    self.error = Some("Invalid Mod name".into());
                } else {
                    self.edit_files(new_mod(name, false));
                }
            }
            KeyCode::Char('s') if ctrl && self.filename.is_none() => {
                return Some(self.apply(false));
            }
            KeyCode::Char('n') if ctrl && matches!(self.target, Target::Files(_)) => {
                self.filename = Some(Editor::default())
            }
            KeyCode::Tab | KeyCode::BackTab if self.filename.is_none() => {
                let step = if key.code == KeyCode::Tab {
                    1
                } else {
                    self.fields.len() - 1
                };
                self.active = (self.active + step) % self.fields.len();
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
                        if let Some(buttons) = &mut preview.buttons {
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
        let title = if self.preview.as_ref().is_some_and(|p| p.buttons.is_none()) {
            if matches!(self.target, Target::Rule(_)) {
                "Rule syntax".to_owned()
            } else {
                "Mod format".to_owned()
            }
        } else if self.preview.is_some() {
            "Confirm changes".to_owned()
        } else if self.filename.is_some() {
            "Add file".into()
        } else {
            match &self.target {
                Target::Loading => "Loading config".into(),
                Target::Name => "New Mod".into(),
                Target::Login(_) => "Add a model".into(),
                Target::Files(files) => format!("Mod · {}", files.name),
                Target::Rule(rule) => format!("Model rule · {}/{}", rule.source, rule.model),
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
                && let Some(buttons) = &mut preview.buttons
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
        } else if !self.fields.is_empty() {
            let label = if self.filename.is_some() {
                "Relative path".to_owned()
            } else if self.fields.len() == 1 {
                self.fields[0].path.clone()
            } else {
                format!(
                    "{} / {}   {}",
                    self.active + 1,
                    self.fields.len(),
                    self.fields[self.active].path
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
                Resource::Mod(name) => EditRequest::Read(ModName { name }),
                Resource::Model(id) => EditRequest::Rule(ModelKey {
                    source: id.source,
                    model: id.name,
                }),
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
