use self::{fs::Fs, mcp::Mcp, skills::Skills};
use super::runtime::Runtime;
use super::source::Reader;
use super::{Modules, TopicHandle};
use ::tools::ToolHost;
use std::path::PathBuf;
use std::sync::Arc;

mod fs;
mod mcp;
mod scope;
mod skills;
pub use scope::{
    ModelSelection, SessionKey, SessionMessage, SessionPage, SessionReport,
};

pub fn hosts(
    reader: Reader,
    runtime: Runtime,
    handle: &TopicHandle,
    modules: Modules,
) -> Vec<Arc<dyn ToolHost>> {
    vec![
        Arc::new(Fs(PathBuf::from(&runtime.info.current_work_directory))),
        Arc::new(Skills(reader)),
        Arc::new(Mcp(runtime.registry.clone())),
        Arc::new(runtime),
        Arc::new(modules),
        Arc::new(handle.scope()),
    ]
}
