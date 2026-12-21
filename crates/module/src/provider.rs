use crate::snapshot::ResourceSnapshot;
use crate::{ModId, ModPackage, ResourceKey, ResourceTypeId};
use schemars::JsonSchema;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceStatus {
    Absent,
    Loaded,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, JsonSchema)]
pub struct ResourceDescriptor {
    pub key: ResourceKey,
    pub name: String,
    pub description: Option<String>,
}

impl ResourceDescriptor {
    pub fn new(key: ResourceKey, name: impl Into<String>, description: Option<String>) -> Self {
        Self {
            key,
            name: name.into(),
            description,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, JsonSchema)]
pub struct ResourceDiagnostic {
    pub mod_id: ModId,
    pub resource_type: ResourceTypeId,
    pub path: PathBuf,
    pub reason: String,
}

impl ResourceDiagnostic {
    pub fn new(
        mod_id: ModId,
        resource_type: ResourceTypeId,
        path: impl Into<PathBuf>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            mod_id,
            resource_type,
            path: path.into(),
            reason: reason.into(),
        }
    }
}

pub trait ResourceProvider: Send + Sync {
    fn resource_type(&self) -> ResourceTypeId;
    fn default_root(&self) -> &'static str;
    fn load(&self, package: &ModPackage) -> ResourceSnapshot;

    /// Only package-relative text files accepted here can be edited
    fn owns(&self, _relative: &Path) -> bool {
        false
    }
}
