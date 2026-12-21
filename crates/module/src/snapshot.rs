use crate::{ModInfo, ResourceDescriptor, ResourceDiagnostic, ResourceStatus};
use quick_xml::{SeError, Writer};
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub trait ResourceCatalog: Any + Send + Sync {
    /// Only explicitly selected fields may enter the model's resource prompt
    fn write_prompt(&self, _writer: &mut Writer<Vec<u8>>) -> Result<(), SeError> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct ResourceSnapshot {
    status: ResourceStatus,
    revision: Option<String>,
    descriptors: Vec<ResourceDescriptor>,
    diagnostics: Vec<ResourceDiagnostic>,
    catalog: Option<Arc<dyn ResourceCatalog>>,
}

impl ResourceSnapshot {
    pub fn absent() -> Self {
        Self {
            status: ResourceStatus::Absent,
            revision: None,
            descriptors: Vec::new(),
            diagnostics: Vec::new(),
            catalog: None,
        }
    }

    pub fn failed(diagnostics: Vec<ResourceDiagnostic>) -> Self {
        Self {
            status: ResourceStatus::Failed,
            revision: None,
            descriptors: Vec::new(),
            diagnostics,
            catalog: None,
        }
    }

    pub fn loaded(
        revision: Option<String>,
        descriptors: Vec<ResourceDescriptor>,
        catalog: Option<Arc<dyn ResourceCatalog>>,
    ) -> Self {
        Self {
            status: ResourceStatus::Loaded,
            revision,
            descriptors,
            diagnostics: Vec::new(),
            catalog,
        }
    }

    pub fn status(&self) -> ResourceStatus {
        self.status
    }

    pub fn revision(&self) -> Option<&str> {
        self.revision.as_deref()
    }

    pub fn descriptors(&self) -> &[ResourceDescriptor] {
        &self.descriptors
    }

    pub fn diagnostics(&self) -> &[ResourceDiagnostic] {
        &self.diagnostics
    }

    pub fn catalog<T: Any>(&self) -> Option<&T> {
        let catalog: &dyn Any = self.catalog.as_deref()?;
        catalog.downcast_ref()
    }
}

#[derive(Clone)]
pub struct ModSnapshot {
    info: ModInfo,
    resources: BTreeMap<String, ResourceSnapshot>,
}

impl ModSnapshot {
    pub fn new(info: ModInfo, resources: BTreeMap<String, ResourceSnapshot>) -> Self {
        Self { info, resources }
    }

    pub fn info(&self) -> &ModInfo {
        &self.info
    }

    pub fn catalogs(&self) -> impl Iterator<Item = (&str, &dyn ResourceCatalog)> {
        self.resources
            .iter()
            .filter_map(|(kind, slot)| Some((kind.as_str(), slot.catalog.as_deref()?)))
    }

    pub fn resource(&self, resource_type: &str) -> Option<&ResourceSnapshot> {
        self.resources.get(resource_type)
    }

    fn changed_since(&self, old: &Self) -> bool {
        self.info != old.info
            || self.resources.len() != old.resources.len()
            || self.resources.iter().zip(&old.resources).any(
                |((id, current), (old_id, previous))| {
                    id != old_id
                        || current.status != previous.status
                        || current.revision != previous.revision
                        || current.descriptors != previous.descriptors
                        || current.diagnostics != previous.diagnostics
                },
            )
    }
}

#[derive(Clone, Default)]
pub struct ModuleSnapshot {
    modules: Arc<BTreeMap<String, ModSnapshot>>,
    diagnostics: Vec<ResourceDiagnostic>,
}

impl ModuleSnapshot {
    pub fn from_modules(modules: BTreeMap<String, ModSnapshot>) -> Self {
        Self::new(modules, Vec::new())
    }

    pub fn new(
        modules: BTreeMap<String, ModSnapshot>,
        mut diagnostics: Vec<ResourceDiagnostic>,
    ) -> Self {
        for module in modules.values() {
            for resource in module.resources.values() {
                for diagnostic in resource.diagnostics() {
                    if !diagnostics.contains(diagnostic) {
                        diagnostics.push(diagnostic.clone());
                    }
                }
            }
        }
        Self {
            modules: Arc::new(modules),
            diagnostics,
        }
    }

    pub fn modules(&self) -> impl Iterator<Item = (&String, &ModSnapshot)> {
        self.modules.iter()
    }

    pub fn descriptors(&self) -> impl Iterator<Item = &ResourceDescriptor> {
        self.modules
            .values()
            .flat_map(|module| module.resources.values())
            .flat_map(|resource| resource.descriptors.iter())
    }

    pub fn status(&self, mod_id: &str, resource_type: &str) -> Option<ResourceStatus> {
        self.modules
            .get(mod_id)
            .and_then(|module| module.resource(resource_type))
            .map(ResourceSnapshot::status)
    }

    pub fn diagnostics(&self) -> &[ResourceDiagnostic] {
        &self.diagnostics
    }

    pub fn active(&self, selected: &BTreeSet<String>) -> ActiveView {
        ActiveView {
            modules: self.modules.clone(),
            selected: selected.clone(),
        }
    }

    pub fn module(&self, id: &str) -> Option<&ModSnapshot> {
        self.modules.get(id)
    }

    /// Providers signal changes to opaque catalog contents through the resource revision
    pub fn changed_modules(&self, previous: &Self) -> BTreeSet<String> {
        let removed = previous
            .modules
            .keys()
            .filter(|id| !self.modules.contains_key(*id));
        let updated = self.modules().filter_map(|(id, module)| {
            previous
                .module(id)
                .is_none_or(|old| module.changed_since(old))
                .then_some(id)
        });
        removed.chain(updated).cloned().collect()
    }
}

pub struct ActiveView {
    modules: Arc<BTreeMap<String, ModSnapshot>>,
    selected: BTreeSet<String>,
}

impl ActiveView {
    pub fn module(&self, id: &str) -> Option<&ModSnapshot> {
        if !self.selected.contains(id) {
            return None;
        }
        self.modules.get(id)
    }

    pub fn selected(&self) -> &BTreeSet<String> {
        &self.selected
    }

    pub fn modules(&self) -> impl Iterator<Item = (&String, &ModSnapshot)> {
        self.selected
            .iter()
            .filter_map(|id| self.modules.get(id).map(|module| (id, module)))
    }

    pub fn descriptors(&self) -> impl Iterator<Item = &ResourceDescriptor> {
        self.modules()
            .flat_map(|(_, module)| module.resources.values())
            .flat_map(|resource| resource.descriptors.iter())
    }

    pub fn status(&self, mod_id: &str, resource_type: &str) -> Option<ResourceStatus> {
        self.module(mod_id)?
            .resource(resource_type)
            .map(ResourceSnapshot::status)
    }

    pub fn catalog<T: Any>(&self, mod_id: &str, resource_type: &str) -> Option<&T> {
        self.module(mod_id)?.resource(resource_type)?.catalog::<T>()
    }
}
