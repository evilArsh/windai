use super::coordinator::Coordinator;
use super::{Result, TopicError};
use module::{ModFiles, ModId, ModInfo, ModPreview, ModuleStore};
use module_models::{ModelEditor, ModelRule, RulePreview};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use std::sync::{Arc, Weak};
use tokio::task::spawn_blocking;

#[derive(Clone)]
pub struct Modules(Weak<Coordinator>);

/// An installed Mod
#[derive(Deserialize, JsonSchema, Debug, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct ModName {
    /// Mod name from its manifest
    pub name: String,
}

/// A model provided by an installed Mod
#[derive(Deserialize, JsonSchema, Debug, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct ModelKey {
    /// Name of the Mod that provides the model
    pub source: String,
    /// Model name within the Mod
    pub model: String,
}

/// A proposed rewrite rule and a sample request
#[derive(Deserialize, JsonSchema, Debug, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct RuleExample {
    /// Model rule to apply to the sample
    pub change: ModelRule,
    /// Sample JSON request body before rewriting
    pub body: Value,
}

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
}

impl Modules {
    pub fn list_mods(&self) -> Result<Vec<ModInfo>> {
        Ok(self.coordinator()?.store.list())
    }

    pub fn diagnostics(&self) -> Result<Vec<module::ResourceDiagnostic>> {
        Ok(self.coordinator()?.store.diagnostics())
    }

    pub async fn read_mod(&self, args: ModName) -> Result<ModFiles> {
        let id = ModId::new(args.name).map_err(TopicError::from)?;
        self.read(move |s| s.read_mod(&id)).await
    }

    pub async fn preview_mod(&self, args: ModFiles) -> Result<ModPreview> {
        self.read(move |s| s.preview_mod(&args)).await
    }

    pub async fn install(&self, args: ModFiles) -> Result<ModInfo> {
        self.change(false, move |s| s.install(args)).await
    }

    pub async fn update(&self, args: ModFiles) -> Result<ModInfo> {
        self.change(false, move |s| s.update(args)).await
    }

    pub async fn rescan(&self) -> Result<Vec<ModInfo>> {
        self.change(true, |s| {
            s.rescan()?;
            Ok(s.list())
        })
        .await
    }

    pub async fn read_rule(&self, args: ModelKey) -> Result<ModelRule> {
        let source = ModId::new(args.source).map_err(TopicError::from)?;
        let model = args.model;
        self.read(move |s| ModelEditor::new(s).read_rule(&source, &model))
            .await
    }

    pub async fn validate_rule(&self, args: ModelRule) -> Result<()> {
        self.read(move |s| ModelEditor::new(s).validate_rule(&args))
            .await
    }

    pub async fn preview_rule(&self, args: RuleExample) -> Result<RulePreview> {
        self.read(move |s| ModelEditor::new(s).preview_rule(&args.change, args.body))
            .await
    }

    pub async fn write_rule(&self, args: ModelRule) -> Result<ModInfo> {
        self.change(false, move |s| ModelEditor::new(s).write_rule(args))
            .await
    }
}
