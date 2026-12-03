mod error;
mod manifest;
mod package;
mod prompt;
mod skills;

pub use error::{ModError, Result};
pub use manifest::{
    MOD_MANIFEST, MOD_MCP_DIR, MOD_PROMPT_EXTS, MOD_PROMPTS_DIR, MOD_SKILLS_DIR, Manifest,
    McpServer, SubRoot,
};
pub use mcp::{McpConfig, McpDefinition};
pub use package::Package;
pub use prompt::PromptMeta;
pub use skills::SkillsMeta;
