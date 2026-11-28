mod error;
mod manifest;
mod package;
mod skills;

pub use error::{ModError, Result};
pub use manifest::{
    MOD_MANIFEST, MOD_MCP_DIR, MOD_PROMPT_EXTS, MOD_PROMPTS_DIR, MOD_SKILLS_DIR, Manifest,
    McpServer, SubRoot,
};
pub use package::Package;
pub use skills::SkillsMeta;
pub use wind_mcp::{McpConfig, McpDefinition};
