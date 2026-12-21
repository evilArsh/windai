use crate::{Error, ModId, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MOD_MANIFEST: &str = "mod.json";

/// Identifies a Mod and sets its initial state in new topics
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Mod ID used during installation. Use one or more ASCII letters, digits, underscores or hyphens
    pub name: String,
    /// Nonblank release label chosen by the Mod author
    pub version: String,
    /// Enable this Mod when creating a topic. Existing topic selections are preserved
    pub default_enabled: bool,
    /// Optional summary of the resources this Mod provides
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}
impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let value: Self = serde_json::from_str(text)?;
        ModId::new(&value.name).map_err(|e| match e {
            Error::InvalidModName(_) => Error::Manifest("invalid name".into()),
            other => other,
        })?;
        if value.version.trim().is_empty() {
            return Err(Error::Manifest("version must not be empty".into()));
        }
        Ok(value)
    }
    pub fn id(&self) -> Result<ModId> {
        ModId::new(self.name.clone())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ModInfo {
    pub id: ModId,
    pub manifest: Manifest,
    pub root: PathBuf,
}
