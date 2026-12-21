use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;
use utils::name::is_name;

/// Nonempty Mod ID using ASCII letters, digits, underscores and hyphens
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String")]
pub struct ModId(String);

impl TryFrom<String> for ModId {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl ModId {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if is_name(&value) {
            Ok(Self(value))
        } else {
            Err(Error::InvalidModName(value))
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl fmt::Display for ModId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Nonempty resource type using ASCII letters, digits, underscores and hyphens
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String")]
pub struct ResourceTypeId(String);

impl TryFrom<String> for ResourceTypeId {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl ResourceTypeId {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if is_name(&value) {
            Ok(Self(value))
        } else {
            Err(Error::InvalidResourceType(value))
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl fmt::Display for ResourceTypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize, JsonSchema,
)]
pub struct ResourceKey {
    pub mod_id: ModId,
    pub resource_type: ResourceTypeId,
    pub local_id: String,
}
impl ResourceKey {
    pub fn new(
        mod_id: ModId,
        resource_type: ResourceTypeId,
        local_id: impl Into<String>,
    ) -> Result<Self> {
        let local_id = local_id.into();
        if local_id.is_empty() {
            return Err(Error::InvalidResourceId(local_id));
        }
        Ok(Self {
            mod_id,
            resource_type,
            local_id,
        })
    }
}
