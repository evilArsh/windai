use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize, JsonSchema,
)]
pub struct ResourceKey {
    pub mod_name: String,
    pub resource_type: String,
    pub local_id: String,
}

impl ResourceKey {
    pub fn new(
        mod_name: impl Into<String>,
        resource_type: impl Into<String>,
        local_id: impl Into<String>,
    ) -> Result<Self> {
        let local_id = local_id.into();
        if local_id.is_empty() {
            return Err(Error::InvalidResourceId(local_id));
        }
        Ok(Self {
            mod_name: mod_name.into(),
            resource_type: resource_type.into(),
            local_id,
        })
    }
}
