use super::{Backend, Refresh, Update};
use crate::app::Reason;
use agent::context::ModelId;
use module::{ModPackage, ResourceDescriptor};
use topic::{Result, TopicSnapshot};

#[derive(Clone, Debug, PartialEq)]
pub enum Resource {
    Mod(String),
    Model(ModelId),
}

#[derive(Default)]
pub struct Catalog {
    pub snapshot: TopicSnapshot,
}

pub struct ModResources<'a> {
    pub package: &'a ModPackage,
    pub resources: Vec<&'a ResourceDescriptor>,
}

impl Catalog {
    pub fn configured_reason(&self) -> Option<Reason> {
        if self.snapshot.config.contains_key(Reason::KEY) {
            Reason::selected(&self.snapshot.config)
        } else {
            Some(Reason::default())
        }
    }

    pub fn reason(&self) -> Reason {
        self.configured_reason().unwrap_or_default()
    }

    pub fn module(&self, name: &str) -> Option<ModResources<'_>> {
        let package = self.snapshot.mods.iter().find(|m| m.name() == name)?;
        let resources = self
            .snapshot
            .resources
            .iter()
            .filter(|r| r.key.mod_name == name)
            .collect();
        Some(ModResources { package, resources })
    }

    pub fn usable_llms(&self) -> usize {
        self.snapshot
            .models
            .iter()
            .filter(|m| m.adapter.is_llm() && m.enabled && m.available)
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
                .filter(|m| m.adapter.is_llm() && m.enabled && m.available)
                .all(|m| match item {
                    Resource::Mod(name) => m.id.source == name.as_str(),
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
    pub(super) async fn set_enabled(&self, item: Resource, enabled: bool) -> Result<Update> {
        match &item {
            Resource::Mod(name) => self.topic.set_mod_enabled(name.clone(), enabled).await?,
            Resource::Model(id) => self.topic.set_model_enabled(id.clone(), enabled).await?,
        }
        self.catalog(Refresh::Selection(item)).await
    }

    pub(super) async fn catalog(&self, change: Refresh) -> Result<Update> {
        let snapshot = self.topic.snapshot().await?;
        let catalog = Catalog { snapshot };
        tracing::debug!(
            installed = catalog.snapshot.installed.len(),
            enabled = catalog.snapshot.mods.len(),
            usable_models = catalog.usable_models(),
            "Mod catalog refreshed"
        );
        Ok(Update::Resources(catalog, change))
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
        let result = app
            .request(Request::SetEnabled(item.clone(), expected))
            .await
            .unwrap();
        let Update::Resources(catalog, Refresh::Selection(changed)) = result else {
            panic!()
        };
        assert_eq!(changed, item);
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
                    "name":source, "version":"1", "default_enabled":true
                })
                .to_string(),
            )
            .unwrap();
            fs::write(
                dir.join("models").join("local.json"),
                json!({
                    "provider":"test_host","adapter":"openai_completion", "base_url":"https://example.invalid",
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
        let catalog = toggle(&mut app, Resource::Mod("one".to_owned()), false).await;
        assert_eq!(catalog.snapshot.models.len(), 1);
        assert_eq!(
            toggle(&mut app, model("two"), false).await.usable_models(),
            0
        );
        let Err(topic::TopicError::UnknownModel(id)) = app.set_enabled(model("one"), true).await
        else {
            panic!("expected an unknown model error")
        };
        assert_eq!(Resource::Model(id), model("one"));
        let catalog = toggle(&mut app, Resource::Mod("one".to_owned()), true).await;
        assert_eq!(catalog.snapshot.models.len(), 2);
        assert_eq!(catalog.usable_models(), 0);
        toggle(&mut app, model("one"), true).await;
        let Update::Resources(catalog, Refresh::Reload) =
            app.request(Request::Reload).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(catalog.usable_models(), 1);
        app.allocator.shutdown().await;
        let reopened = open().await.unwrap();
        let Update::Resources(catalog, Refresh::Sync) =
            reopened.catalog(Refresh::Sync).await.unwrap()
        else {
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
        let content = json!({"name":"demo","version":"1","default_enabled":true}).to_string();
        fs::write(&manifest, &content).unwrap();
        let open = || Backend::open(dirs.clone(), tmp.path(), NonZeroUsize::MIN);
        let mut app = open().await.unwrap();
        let other = app
            .allocator
            .create_topic("other", tmp.path())
            .await
            .unwrap();
        let item = || Resource::Mod("demo".to_owned());
        toggle(&mut app, item(), false).await;
        let Update::Resources(catalog, Refresh::Reload) =
            app.request(Request::Reload).await.unwrap()
        else {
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
    async fn resource_failure_reaches_the_ui_as_the_original_error() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path().join("data"));
        let backend = Backend::open(dirs, tmp.path(), NonZeroUsize::MIN)
            .await
            .unwrap();
        let (tx, requests) = tokio::sync::mpsc::channel(1);
        let (updates, mut rx) = tokio::sync::mpsc::channel(4);
        let Resource::Model(id) = model("missing") else {
            unreachable!()
        };
        let expected = topic::TopicError::UnknownModel(id.clone()).to_string();
        tx.send(Request::SetEnabled(Resource::Model(id), true))
            .await
            .unwrap();
        drop(tx);
        backend.run(requests, updates).await;
        while let Some(update) = rx.recv().await {
            if let Update::SelectionFailed(_, message) = update {
                assert_eq!(message, expected);
                return;
            }
        }
        panic!("expected an error notice");
    }

    #[tokio::test]
    async fn idle_ui_receives_external_install_update_and_topic_selection_changes() {
        use std::time::Duration;
        use tokio::sync::mpsc;
        async fn wait(rx: &mut mpsc::Receiver<Update>, predicate: impl Fn(&Catalog) -> bool) {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match rx.recv().await.unwrap() {
                        Update::Resources(catalog, Refresh::Sync) if predicate(&catalog) => break,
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
        wait(&mut rx, |c| c.snapshot.installed.is_empty()).await;
        let name = "demo".to_owned();
        modules
            .install(ModFiles {
                name: name.clone(),
                revision: None,
                files: [
                    ("mod.json".into(), json!({"name":"demo","version":"1","default_enabled":true}).to_string()),
                    ("models/example.json".into(), json!({
                        "provider":"test_host","adapter":"openai_completion","base_url":"https://example.invalid","api_key":"",
                        "models":[{"name":"chat"}]
                    }).to_string()),
                ].into(),
            })
            .await
            .unwrap();
        wait(&mut rx, |c| {
            matches!(c.snapshot.installed.as_slice(), [package] if package.name() == name)
                && c.snapshot.mods.is_empty()
        })
        .await;
        topic.set_mod_enabled(name.clone(), true).await.unwrap();
        wait(&mut rx, |c| {
            c.selected(&model("demo")) && c.usable_llms() == 0
        })
        .await;
        let mut draft = modules.read_mod(name.clone()).await.unwrap();
        let file = "models/example.json";
        let mut provider: serde_json::Value = serde_json::from_str(&draft.files[file]).unwrap();
        provider["api_key"] = json!("sample");
        draft.files = [(file.to_owned(), provider.to_string())].into();
        modules.update(draft).await.unwrap();
        wait(&mut rx, |c| c.usable_llms() == 1).await;
        let Resource::Model(model_id) = model("demo") else {
            unreachable!()
        };
        topic.set_model_enabled(model_id, false).await.unwrap();
        wait(&mut rx, |c| {
            !c.selected(&model("demo")) && c.snapshot.mods.len() == 1
        })
        .await;
        topic.set_mod_enabled(name, false).await.unwrap();
        wait(&mut rx, |c| c.snapshot.mods.is_empty()).await;
        fs::write(dirs.mod_root("demo").join("mod.json"), "{").unwrap();
        modules.rescan().await.unwrap();
        wait(&mut rx, |c| c.snapshot.diagnostics.len() == 1).await;
        drop(tx);
        task.await.unwrap();
    }
}
