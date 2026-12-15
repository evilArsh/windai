use super::{Backend, Update};
use agent::context::ModelId;
use std::collections::BTreeSet;
use topic::{Result, TopicSnapshot};

#[derive(Debug, PartialEq)]
pub enum Resource {
    Mod(String),
    Model(ModelId),
}

impl Resource {
    pub fn label(&self) -> String {
        match self {
            Self::Mod(name) => format!("Mod {name}"),
            Self::Model(id) => format!("模型 {}/{}", id.source, id.name),
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    pub snapshot: TopicSnapshot,
    pub installed: Vec<String>,
}

impl Catalog {
    pub fn usable_models(&self) -> usize {
        self.snapshot
            .models
            .iter()
            .filter(|m| m.enabled && m.available)
            .count()
    }

    pub fn selected(&self, item: &Resource) -> bool {
        match item {
            Resource::Mod(name) => self.snapshot.enabled_mods.contains(name),
            Resource::Model(id) => self
                .snapshot
                .models
                .iter()
                .any(|m| m.id == *id && m.enabled),
        }
    }
}

impl Backend {
    pub(super) async fn catalog(&self, change: Option<Resource>) -> Result<Update> {
        let catalog = Catalog {
            snapshot: self.topic.snapshot().await?,
            installed: self.allocator.list().into_iter().map(|m| m.name).collect(),
        };
        tracing::debug!(
            installed = catalog.installed.len(),
            enabled = catalog.snapshot.mods.len(),
            usable_models = catalog.usable_models(),
            "Mod catalog refreshed"
        );
        if let Some(item) = &change {
            let enabled = catalog.selected(item);
            match item {
                Resource::Mod(name) => {
                    tracing::info!(module = %name, enabled, "Mod selection changed")
                }
                Resource::Model(id) => tracing::info!(
                    module = %id.source, model = %id.name, enabled, "Model selection changed"
                ),
            }
        }
        Ok(Update::Resources(catalog, change))
    }

    async fn toggle_selection(&self, item: &Resource) -> Result<()> {
        let snapshot = self.topic.snapshot().await?;
        match item {
            Resource::Mod(name) if snapshot.enabled_mods.contains(name) => {
                self.topic.disable_mod(name).await
            }
            Resource::Mod(name) => self.topic.enable_mod(name).await,
            Resource::Model(id) => {
                // set_models replaces the selection across all visible Mods
                let mut enabled: BTreeSet<_> = snapshot
                    .models
                    .into_iter()
                    .filter(|model| model.enabled)
                    .map(|model| model.id)
                    .collect();
                if !enabled.remove(id) {
                    enabled.insert(id.clone());
                }
                self.topic.set_models(enabled).await
            }
        }
    }

    pub(super) async fn toggle(&self, item: Resource) -> Update {
        let label = item.label();
        let result = match self.toggle_selection(&item).await {
            Ok(()) => self.catalog(Some(item)).await,
            Err(error) => Err(error),
        };
        result.unwrap_or_else(|error| {
            tracing::error!(resource = %label, %error, "Resource update failed");
            Update::Notice(format!("更新 {label} 失败 · {error}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Request;
    use serde_json::json;
    use std::fs;
    use std::num::NonZeroUsize;
    use tempfile::TempDir;
    use utils::dirs::AppDirs;

    fn model(source: &str) -> Resource {
        Resource::Model(ModelId {
            source: source.into(),
            name: "chat".into(),
        })
    }

    async fn toggle(app: &mut Backend, item: Resource, expected: bool) -> Catalog {
        let label = item.label();
        let result = app.request(Request::Toggle(item)).await.unwrap();
        let Update::Resources(catalog, Some(changed)) = result else {
            panic!()
        };
        assert_eq!(changed.label(), label);
        assert_eq!(catalog.selected(&changed), expected);
        catalog
    }

    #[tokio::test]
    async fn model_selection_survives_mod_toggles_reload_and_restart() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path().join("data"));
        for source in ["one", "two"] {
            let dir = dirs.mod_root(source);
            fs::create_dir_all(dir.join("models")).unwrap();
            fs::write(
                dir.join("mod.json"),
                json!({
                    "name":source, "version":1, "default_enabled":true
                })
                .to_string(),
            )
            .unwrap();
            fs::write(
                dir.join("models").join("local.json"),
                json!({
                    "adapter":"openai_completion", "base_url":"https://example.invalid",
                    "api_key":"test", "models":[{"name":"chat"}]
                })
                .to_string(),
            )
            .unwrap();
        }
        let open = || Backend::open(dirs.clone(), tmp.path(), NonZeroUsize::MIN);
        let mut app = open().await.unwrap();
        let catalog = toggle(&mut app, model("one"), false).await;
        assert_eq!(catalog.usable_models(), 1);
        assert!(catalog.selected(&model("two")));
        let catalog = toggle(&mut app, Resource::Mod("one".into()), false).await;
        assert_eq!(catalog.snapshot.models.len(), 1);
        assert_eq!(
            toggle(&mut app, model("two"), false).await.usable_models(),
            0
        );
        let Update::Notice(error) = app.request(Request::Toggle(model("one"))).await.unwrap()
        else {
            panic!()
        };
        assert!(error.contains("one/chat") && error.contains("unknown model"));
        let catalog = toggle(&mut app, Resource::Mod("one".into()), true).await;
        assert_eq!(catalog.snapshot.models.len(), 2);
        assert_eq!(catalog.usable_models(), 0);
        toggle(&mut app, model("one"), true).await;
        let Update::Resources(catalog, None) = app.request(Request::Reload).await.unwrap() else {
            panic!()
        };
        assert_eq!(catalog.usable_models(), 1);
        app.allocator.shutdown().await;
        let reopened = open().await.unwrap();
        let Update::Resources(catalog, None) = reopened.catalog(None).await.unwrap() else {
            panic!()
        };
        assert!(catalog.selected(&model("one")));
        assert!(!catalog.selected(&model("two")));
        reopened.allocator.shutdown().await;
    }
}
