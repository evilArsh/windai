use crate::{
    ModId, ModInfo, ResourceDescriptor, ResourceDiagnostic, ResourceStatus, ResourceTypeId,
};
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone)]
pub struct ResourceSnapshot {
    status: ResourceStatus,
    revision: Option<String>,
    descriptors: Vec<ResourceDescriptor>,
    diagnostics: Vec<ResourceDiagnostic>,
    snapshot: Option<Arc<dyn Any + Send + Sync>>,
}

impl ResourceSnapshot {
    pub fn absent() -> Self {
        Self {
            status: ResourceStatus::Absent,
            revision: None,
            descriptors: Vec::new(),
            diagnostics: Vec::new(),
            snapshot: None,
        }
    }

    pub fn failed(diagnostics: Vec<ResourceDiagnostic>) -> Self {
        Self {
            status: ResourceStatus::Failed,
            revision: None,
            descriptors: Vec::new(),
            diagnostics,
            snapshot: None,
        }
    }

    pub fn loaded(
        revision: Option<String>,
        descriptors: Vec<ResourceDescriptor>,
        snapshot: Option<Arc<dyn Any + Send + Sync>>,
    ) -> Self {
        Self {
            status: ResourceStatus::Loaded,
            revision,
            descriptors,
            diagnostics: Vec::new(),
            snapshot,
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
        if self.status != ResourceStatus::Loaded {
            return None;
        }
        self.snapshot.as_deref()?.downcast_ref::<T>()
    }
}

#[derive(Clone)]
pub struct ModSnapshot {
    info: ModInfo,
    resources: BTreeMap<ResourceTypeId, ResourceSnapshot>,
}

impl ModSnapshot {
    pub fn new(info: ModInfo, resources: BTreeMap<ResourceTypeId, ResourceSnapshot>) -> Self {
        Self { info, resources }
    }

    pub fn info(&self) -> &ModInfo {
        &self.info
    }

    pub fn resources(&self) -> impl Iterator<Item = (&ResourceTypeId, &ResourceSnapshot)> {
        self.resources.iter()
    }

    pub fn resource(&self, resource_type: &ResourceTypeId) -> Option<&ResourceSnapshot> {
        self.resources.get(resource_type)
    }
}

#[derive(Clone, Default)]
pub struct ModuleSnapshot {
    modules: BTreeMap<ModId, ModSnapshot>,
    diagnostics: Vec<ResourceDiagnostic>,
}

impl ModuleSnapshot {
    pub fn from_modules(modules: BTreeMap<ModId, ModSnapshot>) -> Self {
        Self::new(modules, Vec::new())
    }

    pub fn new(
        modules: BTreeMap<ModId, ModSnapshot>,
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
            modules,
            diagnostics,
        }
    }

    pub fn modules(&self) -> impl Iterator<Item = (&ModId, &ModSnapshot)> {
        self.modules.iter()
    }

    pub fn descriptors(&self) -> impl Iterator<Item = &ResourceDescriptor> {
        self.modules
            .values()
            .flat_map(|module| module.resources.values())
            .flat_map(|resource| resource.descriptors.iter())
    }

    pub fn status(&self, mod_id: &ModId, resource_type: &ResourceTypeId) -> Option<ResourceStatus> {
        self.modules
            .get(mod_id)
            .and_then(|module| module.resource(resource_type))
            .map(ResourceSnapshot::status)
    }

    pub fn diagnostics(&self) -> &[ResourceDiagnostic] {
        &self.diagnostics
    }

    pub fn active(&self, selected: &BTreeSet<ModId>) -> ActiveView {
        ActiveView {
            snapshot: Arc::new(self.clone()),
            selected: selected.clone(),
        }
    }

    pub(crate) fn module(&self, id: &ModId) -> Option<&ModSnapshot> {
        self.modules.get(id)
    }
}

pub struct ActiveView {
    snapshot: Arc<ModuleSnapshot>,
    selected: BTreeSet<ModId>,
}

impl ActiveView {
    pub fn selected(&self) -> &BTreeSet<ModId> {
        &self.selected
    }

    pub fn modules(&self) -> impl Iterator<Item = (&ModId, &ModSnapshot)> {
        self.selected
            .iter()
            .filter_map(|id| self.snapshot.module(id).map(|module| (id, module)))
    }

    pub fn descriptors(&self) -> impl Iterator<Item = &ResourceDescriptor> {
        self.modules()
            .flat_map(|(_, module)| module.resources.values())
            .flat_map(|resource| resource.descriptors.iter())
    }

    pub fn status(&self, mod_id: &ModId, resource_type: &ResourceTypeId) -> Option<ResourceStatus> {
        if !self.selected.contains(mod_id) {
            return None;
        }
        self.snapshot.status(mod_id, resource_type)
    }

    pub fn catalog<T: Any>(&self, mod_id: &ModId, resource_type: &ResourceTypeId) -> Option<&T> {
        if !self.selected.contains(mod_id) {
            return None;
        }
        self.snapshot
            .module(mod_id)?
            .resource(resource_type)?
            .catalog::<T>()
    }
}
