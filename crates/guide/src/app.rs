use crate::{
    AgentTools, GuideRegistry, GuideTools, TopicTools, fs, mcp::Mcp, runtime, skills, spec,
};
use agent::{
    error::{CoreError, Result},
    router::Router,
    tools::MODEL_SOURCE,
};
use mcp::McpOptions;
use module::ResourceRegistry;
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};
use tools::ToolHost;
use topic::{Allocator, TopicContext};
use utils::dirs::AppDirs;

pub trait GuideContributor {
    fn register(&self, registry: &mut AppRegistry) -> Result<()>;
}

type Factory = dyn Fn(&Arc<GuideRegistry>, &TopicContext) -> Arc<dyn ToolHost> + Send + Sync;

pub struct AppRegistry {
    guides: GuideRegistry,
    resources: ResourceRegistry,
    sources: BTreeMap<String, Box<Factory>>,
}

impl AppRegistry {
    pub fn new(resources: ResourceRegistry) -> Self {
        Self {
            resources,
            guides: GuideRegistry::default(),
            sources: BTreeMap::new(),
        }
    }

    pub fn builtin(resources: ResourceRegistry) -> Result<Self> {
        let mut registry = Self::new(resources);
        spec::register(&mut registry.guides, &registry.resources)?;
        GuideTools::register(&mut registry)?;
        registry.register_host(Arc::new(AgentTools))?;
        registry.register_source(TopicTools::SOURCE, |_, context| {
            Arc::new(TopicTools(context.topic.clone()))
        })?;
        registry.register_source(runtime::RuntimeTools::SOURCE, |_, context| {
            Arc::new(runtime::RuntimeTools(context.runtime.clone()))
        })?;
        registry.register_source(fs::FsTools::SOURCE, |_, context| {
            Arc::new(fs::FsTools(
                context.runtime.environment().current_work_directory.clone(),
            ))
        })?;
        if registry.resources.contains(module_skills::RESOURCE_TYPE) {
            registry.register_source(skills::Skills::SOURCE, |_, context| {
                Arc::new(skills::Skills(context.runtime.resources.clone()))
            })?;
        }
        if registry.resources.contains(module_mcp::RESOURCE_TYPE) {
            registry.register_source(Mcp::SOURCE, |_, context| {
                Arc::new(Mcp(context.runtime.registry().clone()))
            })?;
        }
        Ok(registry)
    }

    pub fn resources(&self) -> &ResourceRegistry {
        &self.resources
    }

    pub fn guides(&self) -> &GuideRegistry {
        &self.guides
    }

    pub fn register_page(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        content: impl Serialize,
    ) -> Result<()> {
        self.guides.register_page(id, title, content)
    }

    pub fn register_host(&mut self, host: Arc<dyn ToolHost>) -> Result<()> {
        self.register_source(host.source().to_owned(), move |_, _| host.clone())
    }

    pub fn register_source(
        &mut self,
        source: impl Into<String>,
        factory: impl Fn(&Arc<GuideRegistry>, &TopicContext) -> Arc<dyn ToolHost>
        + Send
        + Sync
        + 'static,
    ) -> Result<()> {
        let name = source.into();
        if name == MODEL_SOURCE || self.sources.contains_key(&name) {
            return Err(CoreError::ToolNameConflict { name });
        }
        self.sources.insert(name, Box::new(factory));
        Ok(())
    }

    /// Finish registration and share the same guide pages with the caller and every topic.
    pub fn open(
        self,
        dirs: AppDirs,
        options: McpOptions,
    ) -> topic::Result<(Allocator, Arc<GuideRegistry>)> {
        let guides = Arc::new(self.guides);
        let shared_guides = guides.clone();
        let create_router = move |context: &TopicContext| -> topic::Result<Router> {
            let mut router = Router::new();
            for (name, factory) in &self.sources {
                let host = factory(&shared_guides, context);
                if name != host.source() {
                    return Err(CoreError::Internal(format!(
                        "expected host {name}, got {}",
                        host.source()
                    ))
                    .into());
                }
                router.tool_host(host)?;
            }
            Ok(router)
        };
        let allocator =
            Allocator::open_with_factory(dirs, options, self.resources, Arc::new(create_router))?;
        Ok((allocator, guides))
    }
}
