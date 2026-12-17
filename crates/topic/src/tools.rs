use self::{fs::Fs, mcp::Mcp, skills::Skills};
use super::runtime::Runtime;
use super::source::Reader;
use super::{Modules, Result, TopicHandle};
use ::tools::ToolHost;
use agent::error::CoreError;
use agent::router::Router;
use std::path::PathBuf;
use std::sync::Arc;

mod fs;
mod mcp;
mod scope;
mod skills;
pub use scope::{ModelSelection, SessionKey, SessionMessage, SessionPage, SessionReport};

pub fn base_router(hosts: impl IntoIterator<Item = Arc<dyn ToolHost>>) -> Result<Router> {
    let mut router = Router::with_defaults()?;
    for host in hosts {
        // Reject collisions before any topic directory is created. Topic-bound
        // hosts below only become available once a topic has been opened.
        let source = host.source();
        if matches!(
            source,
            "fs" | "skills" | "mcp" | "runtime" | "mods" | "topic"
        ) {
            return Err(CoreError::ToolNameConflict {
                name: source.into(),
            }
            .into());
        }
        router.tool_host(host)?;
    }
    Ok(router)
}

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
