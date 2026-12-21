mod rules;

use super::{Management, Target, new_mod, pretty};
use crate::ui::App;
use crate::ui::input::Editor;
use crate::ui::layout::fit;
use crate::ui::theme::{MINT, MUTED, TEXT, fg};
use agent::tools::ToolId;
use ai::AdapterType::{self, DeepSeekOcr, OpenAICompletion, OpenAIResponses};
use ai::{PROVIDERS, Provider};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use module::ModFiles;
use module_models::{ProviderFile, ProviderModel, provider_path};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;
use serde_json::{Map, Value};
use strum::VariantArray;
use unicode_width::UnicodeWidthStr;
use utils::client;

const NAME: &str = "quickstart";
const ADAPTERS: [AdapterType; AdapterType::VARIANTS.len()] =
    [OpenAIResponses, OpenAICompletion, DeepSeekOcr];

const LABELS: [&str; 5] = ["Provider", "Adapter", "API URL", "Model", "API key"];

pub(super) struct Setup {
    provider: Provider,
    adapter_index: usize,
    active: usize,
    base_url: Editor,
    model: Editor,
    api_key: Editor,
    rows: [Rect; LABELS.len()],
}

impl App {
    pub(in crate::ui) fn start_login(&mut self) {
        self.notice = None;
        let form = Setup::new(Provider::OpenAI);
        self.management = Some(Management::new(Target::Login(Box::new(form))));
    }
}

impl Setup {
    fn new(provider: Provider) -> Self {
        let preset = provider.preset();
        let adapter_index = ADAPTERS
            .iter()
            .position(|&a| preset.url(a).is_some())
            .unwrap_or_default();
        let mut base_url = Editor::default();
        base_url.insert(preset.responses.unwrap_or(preset.completion));
        Self {
            provider,
            adapter_index,
            active: 0,
            base_url,
            model: Editor::default(),
            api_key: Editor::default(),
            rows: [Rect::ZERO; LABELS.len()],
        }
    }

    fn adapter(&self) -> AdapterType {
        ADAPTERS[self.adapter_index]
    }

    pub(super) fn files(&self) -> Result<ModFiles, String> {
        let base_url = self.base_url.value.trim();
        if base_url.contains(char::is_whitespace) || client::endpoint_url(base_url, "").is_err() {
            return Err("Invalid API URL".into());
        }
        let model_id = self.model.value.trim();
        if model_id.is_empty() {
            return Err("Model is required".into());
        }
        let adapter = self.adapter();
        let name = if adapter.is_llm()
            && let Some((prefix, name)) = model_id.rsplit_once('/')
        {
            if !prefix
                .split('/')
                .all(|part| ToolId::model(NAME, part).valid())
            {
                return Err("Invalid model name".into());
            }
            name
        } else {
            model_id
        };
        if !utils::name::is_model_name(name) || !ToolId::model(NAME, name).valid() {
            return Err("Invalid model name".into());
        }
        let key = self.api_key.value.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Invalid API key".into());
        }
        let config = adapter.is_llm().then(|| {
            let mut config = Map::new();
            config.insert("stream".into(), Value::Bool(true));
            if name != model_id {
                config.insert("model".into(), Value::String(model_id.into()));
            }
            config
        });
        let provider = ProviderFile {
            provider: self.provider.as_ref().into(),
            adapter,
            base_url: base_url.into(),
            api_key: key.into(),
            endpoint: None,
            models: vec![ProviderModel {
                name: name.into(),
                config,
                description: None,
                context_window: None,
                rule: adapter
                    .is_llm()
                    .then(|| rules::rules(self.provider, adapter)),
            }],
        };
        let mut files = new_mod(NAME.to_owned(), true);
        files.files.insert(provider_path(1), pretty(&provider));
        Ok(files)
    }

    pub(super) fn summary(&self) -> String {
        let note = if self.adapter().is_ocr() {
            "OCR only. Chat is unavailable.\n"
        } else {
            ""
        };
        format!(
            "Add this model to the {NAME} Mod and enable it in this topic.\n\nProvider  {} ({})\nAPI URL   {}\nAdapter   {}\nModel     {}\n\n{note}The API key will be stored locally in plain text.",
            self.provider.preset().name,
            self.provider.as_ref(),
            self.base_url.value.trim(),
            self.adapter(),
            self.model.value.trim()
        )
    }

    fn cycle(&mut self, code: KeyCode) {
        let next = |index: usize, len: usize| {
            let step = if code == KeyCode::Left { len - 1 } else { 1 };
            (index + step) % len
        };
        match self.active {
            0 => {
                *self = Self {
                    rows: self.rows,
                    ..Self::new(PROVIDERS[next(self.provider as usize, PROVIDERS.len())])
                };
            }
            1 => {
                self.adapter_index = next(self.adapter_index, ADAPTERS.len());
                let preset = self.provider.preset();
                let current = self.base_url.value.as_str();
                if let Some(url) = preset.url(self.adapter())
                    && current != url
                    && (Some(current) == preset.responses || current == preset.completion)
                {
                    self.base_url = Editor::default();
                    self.base_url.insert(url);
                }
            }
            _ => (),
        }
    }

    pub(super) fn click(&mut self, point: Position) {
        if let Some(i) = self.rows.iter().position(|r| r.contains(point)) {
            if self.active == i {
                self.cycle(KeyCode::Right);
            } else {
                self.active = i;
            }
        }
    }

    fn input(&mut self) -> Option<&mut Editor> {
        match self.active {
            2 => Some(&mut self.base_url),
            3 => Some(&mut self.model),
            4 => Some(&mut self.api_key),
            _ => None,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(input) = self.input() {
            input.insert(text.trim());
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('s') if ctrl => return true,
            KeyCode::Enter if self.active == 4 => return true,
            KeyCode::Enter | KeyCode::Tab | KeyCode::Down => {
                self.active = (self.active + 1) % LABELS.len()
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.active = (self.active + LABELS.len() - 1) % LABELS.len()
            }
            KeyCode::Left | KeyCode::Right if self.active <= 1 => {
                self.cycle(key.code);
            }
            KeyCode::Char('j') if ctrl => (),
            _ => {
                if let Some(input) = self.input() {
                    input.key(key);
                }
            }
        }
        false
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.rows.fill(Rect::ZERO);
        let preset = self.provider.preset();
        let adapter = self.adapter();
        let offset = 3 + LABELS.iter().map(|label| label.width()).max().unwrap_or(0) as u16;
        let available = usize::from(area.width.saturating_sub(offset));
        let stacked = ADAPTERS.iter().any(|a| a.as_ref().width() > available);
        let offset = if stacked { 0 } else { offset };
        let width = area.width - offset;
        let field_height = 1 + u16::from(stacked);
        let gap = u16::from(!stacked && area.height >= LABELS.len() as u16 * 2 - 1);
        let stride = field_height + gap;
        let visible = usize::from((area.height + gap) / stride);
        let start = (self.active + 1).saturating_sub(visible);
        for (i, label) in LABELS.iter().enumerate().skip(start).take(visible) {
            let y = area.y + (i - start) as u16 * stride;
            let row = Rect::new(area.x, y, area.width, field_height);
            self.rows[i] = row;
            let focused = i == self.active;
            let (prefix, style) = if focused {
                ("› ", fg(MINT).bold())
            } else {
                ("  ", fg(MUTED))
            };
            frame.render_widget(Span::styled(format!("{prefix}{label}"), style), row);
            let input = Rect::new(row.x + offset, row.bottom() - 1, width, 1);
            match i {
                0 | 1 => {
                    let value = if i == 0 {
                        preset.name
                    } else {
                        adapter.as_ref()
                    };
                    let choice = if value.width() + 4 <= usize::from(width) {
                        format!("‹ {value} ›")
                    } else {
                        fit(value, width.into())
                    };
                    frame.render_widget(Span::styled(choice, fg(TEXT)), input);
                }
                4 => self.api_key.draw_masked(frame, input, focused),
                _ => {
                    let editor = if i == 2 {
                        &mut self.base_url
                    } else {
                        &mut self.model
                    };
                    if focused {
                        editor.layout(input.width.saturating_sub(1));
                        editor.draw(frame, input, true);
                    } else {
                        frame.render_widget(
                            Span::styled(fit(&editor.value, width.into()), fg(TEXT)),
                            input,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ADAPTERS, OpenAICompletion, OpenAIResponses, PROVIDERS, Setup};
    use ai::{Body, Provider, adapter_of};
    use crossterm::event::KeyCode;
    use module::ModuleStore;
    use serde_json::Value;
    use tempfile::TempDir;
    use utils::dirs::AppDirs;

    #[test]
    fn switching_protocols_tracks_only_the_official_urls() {
        for (provider, responses, completion) in [
            (
                Provider::Zhipu,
                "https://open.bigmodel.cn/api/v1",
                "https://open.bigmodel.cn/api/paas/v4",
            ),
            (
                Provider::IFlytekSpark,
                "https://maas-api.cn-huabei-1.xf-yun.com/v1",
                "https://maas-api.cn-huabei-1.xf-yun.com/v2",
            ),
        ] {
            let mut form = Setup::new(provider);
            form.model.insert("custom-model");
            form.api_key.insert("example-key");
            form.key(KeyCode::Tab.into());
            assert_eq!(form.base_url.value, responses);
            form.key(KeyCode::Right.into());
            assert_eq!(form.adapter(), OpenAICompletion);
            assert_eq!(form.base_url.value, completion);
            form.key(KeyCode::Left.into());
            assert_eq!(form.base_url.value, responses);
            form.base_url.insert("/custom");
            form.key(KeyCode::Right.into());
            assert_eq!(form.base_url.value, format!("{responses}/custom"));
            assert_eq!(form.model.value, "custom-model");
            assert_eq!(form.api_key.value, "example-key");
        }
    }

    #[tokio::test]
    async fn siliconflow_preserves_the_full_model_id_in_the_request() {
        let dir = TempDir::new().unwrap();
        let store =
            ModuleStore::open(AppDirs::under(dir.path()), module_builtin::registry()).unwrap();
        let mut form = Setup::new(Provider::SiliconFlow);
        form.api_key.insert("example-key");
        let model_id = "Pro/deepseek-ai/DeepSeek-V4-Flash";
        form.model.insert(model_id);
        assert!(form.summary().contains(model_id));
        store.install(form.files().unwrap()).unwrap();
        let snapshot = store.snapshot();
        let selected = snapshot.modules().map(|(id, _)| id.clone()).collect();
        let active = snapshot.active(&selected);
        let model = module_models::iter(&active).next().unwrap();
        assert_eq!(model.name, "DeepSeek-V4-Flash");
        assert_eq!(model.provider, Provider::SiliconFlow.as_ref());
        assert_eq!(model.adapter, OpenAICompletion);
        let adapter = adapter_of(model.adapter);
        let Body::Json(body) = adapter.body(model, &[], None).await.unwrap() else {
            panic!("expected a JSON request")
        };
        assert_eq!(body["model"], model_id);
    }

    #[test]
    fn every_preset_and_adapter_passes_the_installation_preview() {
        let dir = TempDir::new().unwrap();
        let store =
            ModuleStore::open(AppDirs::under(dir.path()), module_builtin::registry()).unwrap();
        for &provider in PROVIDERS {
            let preset = provider.preset();
            let mut form = Setup::new(provider);
            form.paste("custom_host");
            assert_eq!(form.provider, provider);
            let preferred = if provider == Provider::SiliconFlow {
                OpenAICompletion
            } else {
                OpenAIResponses
            };
            assert_eq!(form.adapter(), preferred, "{}", preset.name);
            assert!(form.model.value.is_empty());
            form.api_key.insert("example-key");
            assert_eq!(form.files().unwrap_err(), "Model is required");
            form.model.insert("   ");
            assert_eq!(form.files().unwrap_err(), "Model is required");
            form.model.insert("example-model");
            form.key(KeyCode::Tab.into());
            let mut seen = Vec::new();
            for _ in ADAPTERS {
                let adapter = form.adapter();
                assert!(!seen.contains(&adapter));
                seen.push(adapter);
                let files = form.files().unwrap();
                let data: Value =
                    serde_json::from_str(&files.files["models/provider.json"]).unwrap();
                assert_eq!(data["provider"], provider.as_ref());
                assert_eq!(data["adapter"], adapter.as_ref());
                if let Some(url) = preset.url(adapter) {
                    assert_eq!(data["base_url"], url);
                }
                assert!(data["models"][0].get("context_window").is_none());
                let preview = store.preview_mod(&files).unwrap();
                assert_eq!(
                    preview.files,
                    ["mod.json", "models/provider.json"],
                    "{}",
                    preset.name
                );
                if adapter.is_llm() {
                    assert_eq!(data["models"][0]["config"]["stream"], true);
                    assert_eq!(data["models"][0]["rule"][0]["path"], "reason");
                } else {
                    assert!(data["models"][0].get("rule").is_none());
                    assert!(data["models"][0].get("config").is_none());
                    assert!(form.summary().contains("OCR"));
                }
                form.key(KeyCode::Right.into());
            }
            assert_eq!(form.adapter(), preferred);
        }
        assert!(store.list().is_empty());
    }
}
