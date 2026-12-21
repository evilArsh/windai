use crate::{Error, ResourceProvider, ResourceTypeId, Result};
use std::path::Path;
use std::sync::Arc;
use utils::name::is_file_component;

#[derive(Default, Clone)]
pub struct ResourceRegistry {
    providers: Vec<Arc<dyn ResourceProvider>>,
}

impl ResourceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Arc<dyn ResourceProvider>) -> Result<()> {
        let resource_type = provider.resource_type();
        if self
            .providers
            .iter()
            .any(|registered| registered.resource_type() == resource_type)
        {
            return Err(Error::DuplicateResourceType(resource_type));
        }
        let root = provider.default_root();
        if !is_file_component(root) || root.eq_ignore_ascii_case(crate::MOD_MANIFEST) {
            return Err(Error::UnsafePath(root.into()));
        }
        if self
            .providers
            .iter()
            .any(|registered| registered.default_root().eq_ignore_ascii_case(root))
        {
            return Err(Error::DuplicateResourceRoot(root.to_owned()));
        }
        self.providers.push(provider);
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn ResourceProvider>> {
        self.providers.iter()
    }

    pub(crate) fn editable(&self, path: &Path) -> bool {
        path == Path::new(crate::MOD_MANIFEST)
            || self
                .iter()
                .any(|p| path.starts_with(p.default_root()) && p.owns(path))
    }

    pub fn get(&self, resource_type: &ResourceTypeId) -> Option<&Arc<dyn ResourceProvider>> {
        self.providers
            .iter()
            .find(|provider| &provider.resource_type() == resource_type)
    }
}
