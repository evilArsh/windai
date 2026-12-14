use self::{fs::Fs, mcp::Mcp, skills::Skills};
use super::source::Reader;
use ::mcp::RegistryHandle;
use agent::tools::ToolHost;
use std::sync::Arc;

mod fs;
mod mcp;
mod skills;

pub fn hosts(reader: Reader, registry: RegistryHandle) -> Vec<Arc<dyn ToolHost>> {
    vec![
        Arc::new(Fs),
        Arc::new(Skills(reader)),
        Arc::new(Mcp(registry)),
    ]
}
