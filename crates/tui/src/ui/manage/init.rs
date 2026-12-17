use super::{Management, Target, new_mod, pretty};
use crate::ui::App;
use crate::ui::input::Editor;
use crate::ui::theme::{MINT, MUTED, TEXT, fg};
use agent::tools::ToolId;
use ai::AdapterType::{self, OpenAICompletion, OpenAIResponses};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use module::ModFiles;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;
use serde_json::json;

const NAME: &str = "quickstart";

struct Preset {
    name: &'static str,
    base_url: &'static str,
    model: &'static str,
    adapters: &'static [AdapterType],
}

const PROVIDERS: &[Preset] = &[
    Preset {
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        model: "gpt-5.4-mini",
        adapters: &[OpenAIResponses, OpenAICompletion],
    },
    Preset {
        name: "DeepSeek",
        base_url: "https://api.deepseek.com",
        model: "deepseek-flash",
        adapters: &[OpenAICompletion],
    },
    Preset {
        name: "Qwen",
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        model: "qwen3.7-plus",
        adapters: &[OpenAICompletion, OpenAIResponses],
    },
    Preset {
        name: "Kimi",
        base_url: "https://api.moonshot.cn/v1",
        model: "kimi-k3.1-pro",
        adapters: &[OpenAICompletion, OpenAIResponses],
    },
    Preset {
        name: "Zhipu",
        base_url: "https://open.bigmodel.cn/api/paas/v4",
        model: "glm-5.4",
        adapters: &[OpenAICompletion],
    },
];

const LABELS: [&str; 4] = ["提供商", "适配器", "模型", "API Key"];

#[derive(Default)]
pub(super) struct Setup {
    provider: usize,
    adapter: usize,
    active: usize,
    model: Editor,
    api_key: Editor,
    rows: [Rect; LABELS.len()],
}

impl App {
    pub(in crate::ui) fn start_init(&mut self) {
        if self.catalog.installed.iter().any(|name| name == NAME) {
            self.notice("已安装");
            return;
        }
        self.notice = None;
        self.management = Some(Management::new(Target::Init(Box::default())));
    }
}

impl Setup {
    fn preset(&self) -> &'static Preset {
        &PROVIDERS[self.provider]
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
        let key = self.api_key.value.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("无效的 API Key".into());
        }
        if !ToolId::model(NAME, self.model_name()).valid() {
            return Err("无效的模型名称".into());
        }
        let preset = self.preset();
        let provider = json!({
            "adapter":preset.adapters[self.adapter],
            "base_url":preset.base_url,
            "api_key":key,
            "models":[{"name":self.model_name(), "config":{"stream":true}}]
        });
        let mut files = new_mod(NAME, true);
        files
            .files
            .insert("models/provider.json".into(), pretty(&provider));
        Ok(files)
    }

    pub(super) fn summary(&self) -> String {
        let preset = self.preset();
        format!(
            "安装 {NAME}，在当前话题和新话题中启用\n\n提供商    {}\n服务地址  {}\n适配器    {}\n模型      {}\n\nAPI Key 将以明文保存在本地。",
            preset.name,
            preset.base_url,
            preset.adapters[self.adapter],
            self.model_name()
        )
    }

    fn cycle(&mut self, back: bool) {
        let next = |index: usize, len: usize| (index + if back { len - 1 } else { 1 }) % len;
        match self.active {
            0 => {
                self.provider = next(self.provider, PROVIDERS.len());
                self.adapter = 0;
                self.model = Editor::default();
                self.api_key = Editor::default();
            }
            1 => self.adapter = next(self.adapter, self.preset().adapters.len()),
            _ => (),
        }
    }

    pub(super) fn click(&mut self, point: Position) {
        if let Some(i) = self.rows.iter().position(|r| r.contains(point)) {
            if self.active == i {
                self.cycle(false);
            }
            self.active = i;
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        match self.active {
            2 => self.model.insert(text.trim()),
            3 => self.api_key.insert(text.trim()),
            _ => (),
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('s') if ctrl => return true,
            KeyCode::Enter if self.active == 3 => return true,
            KeyCode::Enter | KeyCode::Tab | KeyCode::Down => {
                self.active = (self.active + 1) % LABELS.len()
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.active = (self.active + LABELS.len() - 1) % LABELS.len()
            }
            KeyCode::Left | KeyCode::Right if self.active <= 1 => {
                self.cycle(key.code == KeyCode::Left);
            }
            KeyCode::Char('j') if ctrl => (),
            _ if self.active == 2 => self.model.key(key),
            _ if self.active == 3 => self.api_key.key(key),
            _ => (),
        }
        false
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.rows.fill(Rect::ZERO);
        let preset = self.preset();
        let step = if area.height >= 9 { 2 } else { 1 };
        let start = if area.height < LABELS.len() as u16 {
            self.active
        } else {
            0
        };
        for (i, label) in LABELS.iter().enumerate().skip(start) {
            let y = area.y + step * (i - start) as u16;
            if y >= area.bottom() {
                break;
            }
            let row = Rect::new(area.x, y, area.width, 1);
            self.rows[i] = row;
            let focused = i == self.active;
            let (prefix, style) = if focused {
                ("› ", fg(MINT).bold())
            } else {
                ("  ", fg(MUTED))
            };
            frame.render_widget(Span::styled(format!("{prefix}{label}"), style), row);
            let input = Rect::new(row.x + 10, y, row.width.saturating_sub(10), 1);
            let value = match i {
                0 => format!("‹ {} ›", preset.name),
                1 if preset.adapters.len() == 1 => preset.adapters[0].to_string(),
                1 => format!("‹ {} ›", preset.adapters[self.adapter]),
                2 if !self.model.value.is_empty() => {
                    self.model.layout(input.width.saturating_sub(1));
                    self.model.draw(frame, input, focused);
                    continue;
                }
                3 if !self.api_key.value.is_empty() => {
                    self.api_key.draw_masked(frame, input, focused);
                    continue;
                }
                _ => {
                    if i == 2 {
                        frame.render_widget(Span::styled(preset.model, fg(MUTED)), input);
                    }
                    if focused && !input.is_empty() {
                        frame.set_cursor_position((input.x, y));
                    }
                    continue;
                }
            };
            frame.render_widget(Span::styled(value, fg(TEXT)), input);
        }
        if area.height >= 9 {
            let url = Rect::new(area.x, area.y + 8, area.width, 1);
            frame.render_widget(Span::styled(preset.base_url, fg(MUTED)), url);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PROVIDERS, Setup};
    use module::ModuleStore;
    use tempfile::TempDir;
    use utils::dirs::AppDirs;

    #[test]
    fn every_preset_and_adapter_passes_the_installation_preview() {
        let dir = TempDir::new().unwrap();
        let store = ModuleStore::open(AppDirs::under(dir.path())).unwrap();
        for (provider, preset) in PROVIDERS.iter().enumerate() {
            for adapter in 0..preset.adapters.len() {
                let mut form = Setup {
                    provider,
                    adapter,
                    ..Default::default()
                };
                form.api_key.insert("example-key");
                let files = form.files().unwrap();
                let preview = store.preview_mod(&files).unwrap();
                assert_eq!(preview.usable_llms, [preset.model], "{}", preset.name);
            }
        }
        assert!(store.list().is_empty());
    }
}
