use agent::error::{CoreError, Result};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct GuidePage {
    pub title: String,
    pub content: serde_json::Value,
}

#[derive(Default)]
pub struct GuideRegistry {
    pages: BTreeMap<String, GuidePage>,
}

impl GuideRegistry {
    pub fn register_page(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        content: impl Serialize,
    ) -> Result<()> {
        let id = id.into();
        if self.pages.contains_key(&id) {
            return Err(CoreError::Denied(format!("duplicate guide page: {id}")));
        }
        let content =
            serde_json::to_value(content).map_err(|e| CoreError::Internal(e.to_string()))?;
        self.pages.insert(
            id,
            GuidePage {
                title: title.into(),
                content,
            },
        );
        Ok(())
    }

    pub fn index(&self) -> BTreeMap<&str, &str> {
        self.pages
            .iter()
            .map(|(id, page)| (id.as_str(), page.title.as_str()))
            .collect()
    }

    pub fn read(&self, id: &str) -> Result<&GuidePage> {
        self.pages
            .get(id)
            .ok_or_else(|| CoreError::Denied(format!("unknown guide page: {id}")))
    }
}
