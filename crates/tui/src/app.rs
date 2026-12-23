use serde_json::{Map, Value};
use strum::{AsRefStr, EnumString, VariantArray};
use tools::{tool, tool_router};

pub struct TuiTools;

#[tool_router(host, source = "tui")]
impl TuiTools {
    #[tool(description = "Show Windai terminal commands, shortcuts and setup help.")]
    pub fn help(&self) -> String {
        crate::ui::help_text()
    }
}

pub const REASONS: &[Reason] = Reason::VARIANTS;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, AsRefStr, EnumString, VariantArray)]
#[strum(serialize_all = "lowercase")]
pub enum Reason {
    None,
    Low,
    #[default]
    Medium,
    High,
    XHigh,
    Max,
}

impl Reason {
    pub const KEY: &'static str = "reason";

    pub fn selected(config: &Map<String, Value>) -> Option<Self> {
        config.get(Self::KEY)?.as_str()?.parse().ok()
    }

    pub fn next(self) -> Self {
        REASONS[(self as usize + 1) % REASONS.len()]
    }

    pub fn config(self) -> Map<String, Value> {
        Map::from_iter([(Self::KEY.into(), self.label().into())])
    }

    pub fn label(&self) -> &str {
        self.as_ref()
    }
}
