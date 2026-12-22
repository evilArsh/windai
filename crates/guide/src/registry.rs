use agent::{
    error::{CoreError, Result},
    router::Router,
    tools::MODEL_SOURCE,
};
use mcp::McpOptions;
use module::{ResourceKey, ResourceRegistry};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};
use tools::ToolHost;
use topic::{ActiveViewReader, Allocator, TopicContext};
use utils::dirs::AppDirs;

pub trait GuideContributor {
    fn register(&self, registry: &mut GuideRegistry) -> Result<()>;
}

#[derive(Clone, Debug, Serialize)]
pub struct GuidePage {
    pub title: String,
    pub content: serde_json::Value,
    #[serde(skip)]
    resource: Option<ResourceKey>,
}

type Factory = dyn Fn(&Arc<GuideRegistry>, &TopicContext) -> Arc<dyn ToolHost> + Send + Sync;

pub struct GuideRegistry {
    /// 保存已注册的资源提供者，例如 models、skills、mcp
    resources: ResourceRegistry,
    /// 帮助文档
    pages: BTreeMap<String, GuidePage>,
    sources: BTreeMap<String, Box<Factory>>,
}

impl GuideRegistry {
    pub fn new(resources: ResourceRegistry) -> Self {
        Self {
            resources,
            pages: BTreeMap::new(),
            sources: BTreeMap::new(),
        }
    }

    pub fn resources(&self) -> &ResourceRegistry {
        &self.resources
    }

    pub fn register_page(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        content: impl Serialize,
    ) -> Result<()> {
        self.add_page(id.into(), title.into(), content, None)
    }

    pub fn register_resource_page(
        &mut self,
        key: ResourceKey,
        id: impl Into<String>,
        title: impl Into<String>,
        content: impl Serialize,
    ) -> Result<()> {
        self.add_page(id.into(), title.into(), content, Some(key))
    }

    fn add_page(
        &mut self,
        id: String,
        title: String,
        content: impl Serialize,
        resource: Option<ResourceKey>,
    ) -> Result<()> {
        if self.pages.contains_key(&id) {
            return Err(CoreError::Denied(format!("duplicate guide page: {id}")));
        }
        let content =
            serde_json::to_value(content).map_err(|e| CoreError::Internal(e.to_string()))?;
        self.pages.insert(
            id,
            GuidePage {
                title,
                resource,
                content,
            },
        );
        Ok(())
    }

    pub fn view(self: &Arc<Self>, resources: &ActiveViewReader) -> GuideView {
        GuideView {
            registry: self.clone(),
            resources: resources.clone(),
        }
    }

    pub fn page(&self, id: &str) -> Option<&GuidePage> {
        self.pages.get(id)
    }

    pub fn register_host(&mut self, host: Arc<dyn ToolHost>) -> Result<()> {
        self.register_source(host.source().to_owned(), move |_, _| host.clone())
    }

    pub fn register_source(
        &mut self,
        source: impl Into<String>,
        factory: impl Fn(&Arc<Self>, &TopicContext) -> Arc<dyn ToolHost> + Send + Sync + 'static,
    ) -> Result<()> {
        let name = source.into();
        if name == MODEL_SOURCE || self.sources.contains_key(&name) {
            return Err(CoreError::ToolNameConflict { name });
        }
        self.sources.insert(name, Box::new(factory));
        Ok(())
    }

    fn router(self: &Arc<Self>, context: &TopicContext) -> topic::Result<Router> {
        let mut router = Router::new();
        for (name, factory) in &self.sources {
            let host = factory(self, context);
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
    }

    pub fn open(self: &Arc<Self>, dirs: AppDirs, options: McpOptions) -> topic::Result<Allocator> {
        let registry = self.clone();
        Allocator::open_with_factory(
            dirs,
            options,
            self.resources.clone(),
            Arc::new(move |context| registry.router(context)),
        )
    }
}

#[derive(Clone)]
pub struct GuideView {
    registry: Arc<GuideRegistry>,
    resources: ActiveViewReader,
}

impl GuideView {
    fn visible(&self) -> impl Iterator<Item = (&str, &GuidePage)> {
        let active = self.resources.snapshot();
        self.registry
            .pages
            .iter()
            .filter(move |(_, page)| {
                page.resource
                    .as_ref()
                    .is_none_or(|key| active.descriptors().any(|item| item.key == *key))
            })
            .map(|(id, page)| (id.as_str(), page))
    }

    pub fn index(&self) -> BTreeMap<&str, &str> {
        self.visible()
            .map(|(id, page)| (id, page.title.as_str()))
            .collect()
    }

    pub fn read(&self, id: &str) -> Result<&GuidePage> {
        self.visible()
            .find_map(|(name, page)| (name == id).then_some(page))
            .ok_or_else(|| CoreError::Denied(format!("unknown guide page: {id}")))
    }
}
