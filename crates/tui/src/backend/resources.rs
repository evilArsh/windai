use super::{Backend, Update};
use agent::context::ModelId;
use module::{ModInfo, ResourceInfo, ResourceKind};
use topic::{Result, TopicSnapshot};

#[derive(Clone, Debug, PartialEq)]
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

pub struct ModResources<'a> {
    pub info: &'a ModInfo,
    pub prompts: Vec<&'a str>,
    pub skills: Vec<&'a ResourceInfo>,
    pub mcp: Vec<&'a ResourceInfo>,
}

impl Catalog {
    pub fn module(&self, name: &str) -> Option<ModResources<'_>> {
        let info = self.snapshot.mods.iter().find(|m| m.name == name)?;
        let mut resources = ModResources {
            info,
            prompts: Vec::new(),
            skills: Vec::new(),
            mcp: Vec::new(),
        };
        for item in self.snapshot.resources.iter().filter(|r| r.source == name) {
            match item.kind {
                ResourceKind::Prompt => resources.prompts.push(&item.name),
                ResourceKind::Skill => resources.skills.push(item),
                ResourceKind::Mcp => resources.mcp.push(item),
            }
        }
        Some(resources)
    }

    pub fn usable_llms(&self) -> usize {
        self.snapshot
            .models
            .iter()
            .filter(|m| m.is_llm && m.enabled && m.available)
            .count()
    }

    pub fn usable_models(&self) -> usize {
        self.snapshot
            .models
            .iter()
            .filter(|m| m.enabled && m.available)
            .count()
    }

    pub fn removes_last_llm(&self, item: &Resource) -> bool {
        self.usable_llms() > 0
            && self
                .snapshot
                .models
                .iter()
                .filter(|m| m.is_llm && m.enabled && m.available)
                .all(|m| match item {
                    Resource::Mod(name) => &m.id.source == name,
                    Resource::Model(id) => &m.id == id,
                })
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
        let snapshot = self.topic.snapshot().await?;
        let installed = snapshot.installed.iter().map(|m| m.name.clone()).collect();
        let catalog = Catalog {
            snapshot,
            installed,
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

    pub(super) async fn set_enabled(&self, item: Resource, enabled: bool) -> Update {
        let label = item.label();
        let change = match &item {
            Resource::Mod(name) if enabled => self.topic.enable_mod(name).await,
            Resource::Mod(name) => self.topic.disable_mod(name).await,
            Resource::Model(id) => self.topic.set_model_enabled(id.clone(), enabled).await,
        };
        let result = match change {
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
    use module::ModFiles;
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
        let result = app
            .request(Request::SetEnabled(item, expected))
            .await
            .unwrap();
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
        let Update::Notice(error) = app
            .request(Request::SetEnabled(model("one"), true))
            .await
            .unwrap()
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

    #[tokio::test]
    async fn disabling_a_mod_persists_only_for_the_current_topic() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path().join("data"));
        let root = dirs.mod_root("demo");
        fs::create_dir_all(&root).unwrap();
        let manifest = root.join("mod.json");
        let content = json!({"name":"demo","version":1,"default_enabled":true}).to_string();
        fs::write(&manifest, &content).unwrap();
        let open = || Backend::open(dirs.clone(), tmp.path(), NonZeroUsize::MIN);
        let mut app = open().await.unwrap();
        let other = app
            .allocator
            .create_topic("other", tmp.path())
            .await
            .unwrap();
        let item = || Resource::Mod("demo".into());
        toggle(&mut app, item(), false).await;
        let Update::Resources(catalog, None) = app.request(Request::Reload).await.unwrap() else {
            panic!()
        };
        assert!(!catalog.selected(&item()));
        assert!(catalog.snapshot.mods.is_empty());
        assert!(
            other
                .snapshot()
                .await
                .unwrap()
                .enabled_mods
                .contains("demo")
        );
        assert_eq!(fs::read_to_string(&manifest).unwrap(), content);
        app.allocator.shutdown().await;
        let mut reopened = open().await.unwrap();
        assert!(
            !reopened
                .topic
                .snapshot()
                .await
                .unwrap()
                .enabled_mods
                .contains("demo")
        );
        toggle(&mut reopened, item(), true).await;
        reopened.allocator.shutdown().await;
    }

    #[tokio::test]
    async fn idle_ui_receives_external_install_update_and_topic_selection_changes() {
        use std::time::Duration;
        use tokio::sync::mpsc;
        use topic::ModName;
        async fn wait(rx: &mut mpsc::Receiver<Update>, predicate: impl Fn(&Catalog) -> bool) {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match rx.recv().await.unwrap() {
                        Update::Resources(catalog, None) if predicate(&catalog) => break,
                        Update::Notice(text) => panic!("{text}"),
                        _ => (),
                    }
                }
            })
            .await
            .expect("catalog did not refresh");
        }
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path().join("data"));
        let backend = Backend::open(dirs.clone(), tmp.path(), NonZeroUsize::MIN)
            .await
            .unwrap();
        let topic = backend.topic.clone();
        let modules = backend.allocator.modules();
        let (tx, requests) = mpsc::channel(4);
        let (updates, mut rx) = mpsc::channel(8);
        let task = tokio::spawn(backend.run(requests, updates));
        wait(&mut rx, |c| c.installed.is_empty()).await;
        let name = || ModName {
            name: "demo".into(),
        };
        modules
            .install(ModFiles {
                name: name().name,
                revision: None,
                files: [
                    ("mod.json".into(), json!({"name":"demo","version":1}).to_string()),
                    ("models/example.json".into(), json!({
                        "adapter":"openai_completion","base_url":"https://example.invalid","api_key":"",
                        "models":[{"name":"chat"}]
                    }).to_string()),
                ].into(),
            })
            .await
            .unwrap();
        wait(&mut rx, |c| {
            c.installed == ["demo"] && c.snapshot.mods.is_empty()
        })
        .await;
        topic.enable_mod("demo").await.unwrap();
        wait(&mut rx, |c| {
            c.selected(&model("demo")) && c.usable_llms() == 0
        })
        .await;
        let mut draft = modules.read_mod(name()).await.unwrap();
        let file = "models/example.json";
        let mut provider: serde_json::Value = serde_json::from_str(&draft.files[file]).unwrap();
        provider["api_key"] = json!("sample");
        draft.files = [(file.to_owned(), provider.to_string())].into();
        modules.update(draft).await.unwrap();
        wait(&mut rx, |c| c.usable_llms() == 1).await;
        let Resource::Model(id) = model("demo") else {
            unreachable!()
        };
        topic.set_model_enabled(id, false).await.unwrap();
        wait(&mut rx, |c| {
            !c.selected(&model("demo")) && c.snapshot.mods.len() == 1
        })
        .await;
        topic.disable_mod("demo").await.unwrap();
        wait(&mut rx, |c| c.snapshot.mods.is_empty()).await;
        fs::write(dirs.mod_root("demo").join("mod.json"), "{").unwrap();
        modules.rescan().await.unwrap();
        wait(&mut rx, |c| c.snapshot.diagnostics.len() == 1).await;
        drop(tx);
        task.await.unwrap();
    }
}
