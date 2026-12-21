use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::path::PathBuf;
use utils::name::is_name;

pub const MOD_MANIFEST: &str = "mod.json";

pub fn deserialize_mod_name<'de, D: Deserializer<'de>>(
    input: D,
) -> std::result::Result<String, D::Error> {
    let name = String::deserialize(input)?;
    if !is_name(&name) {
        return Err(de::Error::custom(Error::InvalidModName));
    }
    Ok(name)
}

/// Identifies a Mod and sets its initial state in new topics
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Unique Mod name using ASCII letters, digits, underscores and hyphens
    #[serde(deserialize_with = "deserialize_mod_name")]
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
        if value.version.trim().is_empty() {
            return Err(Error::Manifest("version must not be empty".into()));
        }
        Ok(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ModInfo {
    pub id: String,
    pub manifest: Manifest,
    pub root: PathBuf,
}
