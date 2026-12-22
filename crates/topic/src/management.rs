use super::coordinator::Coordinator;
use super::{Result, TopicError};
use module::{ModFiles, ModPackage, ModPreview, ModuleStore};
use module_models::{ModelEditor, ModelKey, ModelRule, RulePreview};
use serde_json::Value;
use std::sync::{Arc, Weak};
use tokio::task::spawn_blocking;

#[derive(Clone)]
pub struct Modules(Weak<Coordinator>);

impl Modules {
    pub(crate) fn new(coordinator: &Arc<Coordinator>) -> Self {
        Self(Arc::downgrade(coordinator))
    }

    fn coordinator(&self) -> Result<Arc<Coordinator>> {
        self.0.upgrade().ok_or(TopicError::Closed)
    }

    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&ModuleStore) -> module::Result<T> + Send + 'static,
    ) -> Result<T> {
        let coordinator = self.coordinator()?;
        Ok(spawn_blocking(move || f(&coordinator.store)).await??)
    }

    pub(crate) async fn change<T: Send + 'static>(
        &self,
        retry: bool,
        f: impl FnOnce(&ModuleStore) -> module::Result<T> + Send + 'static,
    ) -> Result<T> {
        let coordinator = self.coordinator()?;
        spawn_blocking(move || coordinator.update(retry, f)).await?
    }

    pub fn list_mods(&self) -> Result<Vec<ModPackage>> {
        Ok(self.coordinator()?.store.list())
    }

    pub fn diagnostics(&self) -> Result<Vec<module::ResourceDiagnostic>> {
        Ok(self.coordinator()?.store.diagnostics())
    }

    pub async fn read_mod(&self, name: String) -> Result<ModFiles> {
        self.read(move |s| s.read_mod(&name)).await
    }

    pub async fn preview_mod(&self, files: ModFiles) -> Result<ModPreview> {
        self.read(move |s| s.preview_mod(&files)).await
    }

    pub async fn install(&self, files: ModFiles) -> Result<ModPackage> {
        self.change(false, move |s| s.install(files)).await
    }

    pub async fn update(&self, files: ModFiles) -> Result<ModPackage> {
        self.change(false, move |s| s.update(files)).await
    }

    pub async fn rescan(&self) -> Result<Vec<ModPackage>> {
        self.change(true, |s| {
            s.rescan()?;
            Ok(s.list())
        })
        .await
    }

    pub async fn read_rule(&self, target: ModelKey) -> Result<ModelRule> {
        self.read(move |s| ModelEditor::new(s).read_rule(target))
            .await
    }

    pub async fn validate_rule(&self, change: ModelRule) -> Result<()> {
        self.read(move |s| ModelEditor::new(s).validate_rule(&change))
            .await
    }

    pub async fn preview_rule(&self, change: ModelRule, body: Value) -> Result<RulePreview> {
        self.read(move |s| ModelEditor::new(s).preview_rule(&change, body))
            .await
    }

    pub async fn write_rule(&self, change: ModelRule) -> Result<ModPackage> {
        self.change(false, move |s| ModelEditor::new(s).write_rule(change))
            .await
    }
}
