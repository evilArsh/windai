mod fs;
mod host;
mod mcp;
mod nodes;
mod registry;
mod runtime;
mod scope;
mod skills;
mod spec;

pub use agent::error::{CoreError as GuideError, Result};
pub use host::{GuideTools, PageQuery, approval_scope};
pub use nodes::AgentTools;
pub use registry::{GuideContributor, GuidePage, GuideRegistry, GuideView};
pub use scope::{
    ModelSelection, SessionKey, SessionMessage, SessionPage, SessionReport, TopicTools,
};
pub use spec::{MOD_GUIDE, RULE_GUIDE};

use module::ResourceRegistry;
use std::sync::Arc;

impl GuideRegistry {
    pub fn builtin(resources: ResourceRegistry) -> Result<Self> {
        let mut registry = Self::new(resources);
        spec::register(&mut registry)?;
        GuideTools::register(&mut registry)?;
        registry.register_host(Arc::new(AgentTools))?;
        registry.register_source(TopicTools::SOURCE, |_, context| {
            Arc::new(TopicTools(context.topic.clone()))
        })?;
        registry.register_source(runtime::RuntimeTools::SOURCE, |_, context| {
            Arc::new(runtime::RuntimeTools(context.runtime.clone()))
        })?;
        registry.register_source(fs::FsTools::SOURCE, |_, context| {
            Arc::new(fs::FsTools(topic::fs::Fs(
                context.runtime.environment().current_work_directory.clone(),
            )))
        })?;
        if registry
            .resources()
            .get(&module_skills::resource_type())
            .is_some()
        {
            registry.register_source(skills::Skills::SOURCE, |_, context| {
                Arc::new(skills::Skills(context.runtime.resources.clone()))
            })?;
        }
        if registry
            .resources()
            .get(&module_mcp::resource_type())
            .is_some()
        {
            registry.register_source(mcp::Mcp::SOURCE, |_, context| {
                Arc::new(mcp::Mcp(context.runtime.registry().clone()))
            })?;
        }
        Ok(registry)
    }
}
