mod rules;

use super::{Management, Target, new_mod, pretty};
use crate::ui::App;
use crate::ui::input::Editor;
use crate::ui::layout::fit;
use crate::ui::theme::{MINT, MUTED, TEXT, fg};
use crate::ui::widgets::Buttons;
use agent::tools::ToolId;
use ai::AdapterType::{self, OpenAICompletion, OpenAIResponses};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use module::ModFiles;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;
use serde_json::json;
use std::array;
use strum::VariantArray;
use utils::client;

const NAME: &str = "quickstart";
const ADAPTERS: &[AdapterType] = AdapterType::VARIANTS;

struct Preset {
    name: &'static str,
    base_url: &'static str,
    model: &'static str,
    window: &'static str,
    adapter: AdapterType,
}

const PROVIDERS: &[Preset] = &[
    Preset {
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        model: "gpt-5.4-mini",
        window: "400k",
        adapter: OpenAIResponses,
    },
    Preset {
        name: "DeepSeek",
        base_url: "https://api.deepseek.com",
        model: "deepseek-flash",
        window: "1m",
        adapter: OpenAICompletion,
    },
    Preset {
        name: "Qwen",
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        model: "qwen3.7-plus",
        window: "1m",
        adapter: OpenAICompletion,
    },
    Preset {
        name: "Kimi",
        base_url: "https://api.moonshot.cn/v1",
        model: "kimi-k3.1-pro",
        window: "1m",
        adapter: OpenAICompletion,
    },
    Preset {
        name: "Zhipu",
        base_url: "https://open.bigmodel.cn/api/paas/v4",
        model: "glm-5.4",
        window: "1m",
        adapter: OpenAICompletion,
    },
];

const LABELS: [&str; 5] = ["Provider", "Adapter", "API URL", "Model", "API key"];

pub(super) struct Setup {
    provider: usize,
    adapters: Buttons<{ ADAPTERS.len() }>,
    active: usize,
    base_url: Editor,
    model: Editor,
    api_key: Editor,
    rows: [Rect; LABELS.len()],
}

impl App {
    pub(in crate::ui) fn start_init(&mut self) {
        if self.catalog.installed.iter().any(|name| name == NAME) {
            self.notice("Quickstart already installed");
            return;
        }
        self.notice = None;
        self.management = Some(Management::new(Target::Init(Box::new(Setup::new(0)))));
    }
}

impl Setup {
    fn new(provider: usize) -> Self {
        let preset = &PROVIDERS[provider];
        let selected = ADAPTERS
            .iter()
            .position(|&a| a == preset.adapter)
            .unwrap_or_default();
        let mut base_url = Editor::default();
        base_url.insert(preset.base_url);
        Self {
            provider,
            adapters: Buttons::new(array::from_fn(|i| ADAPTERS[i].as_ref()))
                .with_selected(selected),
            active: 0,
            base_url,
            model: Editor::default(),
            api_key: Editor::default(),
            rows: [Rect::ZERO; LABELS.len()],
        }
    }

    fn preset(&self) -> &'static Preset {
        &PROVIDERS[self.provider]
    }

    fn adapter(&self) -> AdapterType {
        ADAPTERS[self.adapters.selected().unwrap_or_default()]
    }

    fn model_name(&self) -> &str {
        let name = self.model.value.trim();
        if name.is_empty() {
            self.preset().model
        } else {
            name
        }
    }

    pub(super) fn files(&self) -> Result<ModFiles, String> {
        let base_url = self.base_url.value.trim();
        if base_url.contains(char::is_whitespace) || client::endpoint_url(base_url, "").is_err() {
            return Err("Invalid API URL".into());
        }
        let key = self.api_key.value.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Invalid API key".into());
        }
        if !ToolId::model(NAME, self.model_name()).valid() {
            return Err("Invalid model name".into());
        }
        let mut model = json!({"name":self.model_name()});
        if self.adapter().is_llm() {
            if self.model_name() == self.preset().model && base_url == self.preset().base_url {
                model["context_window"] = json!(self.preset().window);
            }
            model["config"] = json!({"stream":true});
            model["rule"] = rules::rules(self.preset().name, self.adapter());
        }
        let provider = json!({
            "adapter":self.adapter(),
            "base_url":base_url,
            "api_key":key,
            "models":[model]
        });
        let mut files = new_mod(NAME, true);
        files
            .files
            .insert("models/provider.json".into(), pretty(&provider));
        Ok(files)
    }

    pub(super) fn summary(&self) -> String {
        let note = if self.adapter().is_ocr() {
            "OCR only. Chat is unavailable.\n"
        } else {
            ""
        };
        format!(
            "Install {NAME} for this and new topics.\n\nProvider  {}\nAPI URL   {}\nAdapter   {}\nModel     {}\n\n{note}The API key will be stored locally in plain text.",
            self.preset().name,
            self.base_url.value.trim(),
            self.adapter(),
            self.model_name()
        )
    }

    fn cycle(&mut self, code: KeyCode) {
        match self.active {
            0 => {
                let len = PROVIDERS.len();
                let step = if code == KeyCode::Left { len - 1 } else { 1 };
                *self = Self::new((self.provider + step) % len);
            }
            1 => {
                self.adapters.key(code);
            }
            _ => (),
        }
    }

    pub(super) fn click(&mut self, point: Position) {
        if let Some(i) = self.rows.iter().position(|r| r.contains(point)) {
            if i == 1 {
                self.adapters.click(point);
            } else if self.active == i {
                self.cycle(KeyCode::Right);
            }
            self.active = i;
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
        let preset = self.preset();
        let offset = 3 + LABELS.iter().map(|label| label.len()).max().unwrap_or(0) as u16;
        let stacked = usize::from(area.width.saturating_sub(offset)) < self.adapters.label_width();
        let offset = if stacked { 0 } else { offset };
        let width = area.width - offset;
        let field_height = 1 + u16::from(stacked);
        let extra = self.adapters.rows(width).saturating_sub(1);
        let height = |i| field_height + if i == 1 { extra } else { 0 };
        let gap = u16::from(!stacked && area.height >= LABELS.len() as u16 * 2 - 1 + extra);
        let mut start = self.active;
        let mut used = height(start);
        while start > 0 && used + height(start - 1) + gap <= area.height {
            start -= 1;
            used += height(start) + gap;
        }
        let mut y = area.y;
        for (i, label) in LABELS.iter().enumerate().skip(start) {
            if y + height(i) > area.bottom() && i != self.active {
                break;
            }
            let row = Rect::new(area.x, y, area.width, height(i)).intersection(area);
            self.rows[i] = row;
            let focused = i == self.active;
            let (prefix, style) = if focused {
                ("› ", fg(MINT).bold())
            } else {
                ("  ", fg(MUTED))
            };
            frame.render_widget(Span::styled(format!("{prefix}{label}"), style), row);
            let input = Rect::new(
                row.x + offset,
                y + field_height - 1,
                width,
                row.height + 1 - field_height,
            );
            match i {
                0 => frame.render_widget(
                    Span::styled(format!("‹ {} ›", preset.name), fg(TEXT)),
                    input,
                ),
                1 => self.adapters.draw(frame, input),
                3 if self.model.value.is_empty() => {
                    frame.render_widget(Span::styled(preset.model, fg(MUTED)), input);
                    if focused && !input.is_empty() {
                        frame.set_cursor_position((input.x, input.y));
                    }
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
            y += row.height + gap;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ADAPTERS, PROVIDERS, Setup};
    use crossterm::event::KeyCode;
    use module::ModuleStore;
    use serde_json::Value;
    use tempfile::TempDir;
    use utils::dirs::AppDirs;

    #[test]
    fn every_preset_and_adapter_passes_the_installation_preview() {
        let dir = TempDir::new().unwrap();
        let store = ModuleStore::open(AppDirs::under(dir.path())).unwrap();
        for (provider, preset) in PROVIDERS.iter().enumerate() {
            let mut form = Setup::new(provider);
            assert_eq!(form.adapter(), preset.adapter);
            form.api_key.insert("example-key");
            form.key(KeyCode::Tab.into());
            let mut seen = Vec::new();
            for _ in ADAPTERS {
                let adapter = form.adapter();
                assert!(!seen.contains(&adapter));
                seen.push(adapter);
                let files = form.files().unwrap();
                let data: Value =
                    serde_json::from_str(&files.files["models/provider.json"]).unwrap();
                assert_eq!(data["adapter"], adapter.as_ref());
                assert_eq!(data["base_url"], preset.base_url);
                let preview = store.preview_mod(&files).unwrap();
                assert_eq!(preview.models, [preset.model], "{}", preset.name);
                if adapter.is_llm() {
                    assert_eq!(preview.usable_llms, [preset.model]);
                    assert_eq!(data["models"][0]["context_window"], preset.window);
                    assert_eq!(data["models"][0]["config"]["stream"], true);
                    assert_eq!(data["models"][0]["rule"][0]["path"], "reason");
                } else {
                    assert!(preview.usable_llms.is_empty());
                    assert!(data["models"][0].get("context_window").is_none());
                    assert!(data["models"][0].get("rule").is_none());
                    assert!(data["models"][0].get("config").is_none());
                    assert!(form.summary().contains("OCR"));
                }
                form.key(KeyCode::Right.into());
            }
            assert_eq!(form.adapter(), preset.adapter);
        }
        assert!(store.list().is_empty());
    }
}
