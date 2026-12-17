use super::coordinator::Coordinator;
use super::{Result, TopicError};
use module::{ModFiles, ModInfo, ModPreview, ModelRule, ModuleStore, RulePreview};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use std::sync::{Arc, Weak};
use tokio::task::spawn_blocking;
use tools::{tool, tool_router};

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

#[tool_router(host, source = "mods")]
impl Modules {
    #[tool(description = "Show the Mod format, defaults and examples.")]
    pub fn mod_spec(&self) -> Result<Value> {
        Ok(self.coordinator()?.store.mod_spec())
    }

    #[tool(description = "List installed Mods, including disabled ones.")]
    pub fn list_mods(&self) -> Result<Vec<ModInfo>> {
        Ok(self.coordinator()?.store.list())
    }

    #[tool(description = "Show Mod scan errors and whether the last valid version remains active.")]
    pub fn diagnostics(&self) -> Result<Vec<module::ModDiagnostic>> {
        Ok(self.coordinator()?.store.diagnostics())
    }

    #[tool(description = "Read a Mod's editable files and revision with secrets masked.")]
    pub async fn read_mod(&self, args: ModName) -> Result<ModFiles> {
        self.read(move |s| s.read_mod(&args.name)).await
    }

    #[tool(
        description = "Validate a Mod installation or update and preview affected files and models."
    )]
    pub async fn preview_mod(&self, args: ModFiles) -> Result<ModPreview> {
        self.read(move |s| s.preview_mod(&args)).await
    }

    #[tool(description = "Install a new Mod without enabling it in this topic.")]
    pub async fn install(&self, args: ModFiles) -> Result<ModInfo> {
        self.change(false, move |s| s.install(args)).await
    }

    #[tool(description = "Update shared Mod files for all topics using the Mod.")]
    pub async fn update(&self, args: ModFiles) -> Result<ModInfo> {
        self.change(false, move |s| s.update(args)).await
    }

    #[tool(description = "Rescan installed Mods and retry failed MCP services.")]
    pub async fn rescan(&self) -> Result<Vec<ModInfo>> {
        self.change(true, |s| {
            s.rescan()?;
            Ok(s.list())
        })
        .await
    }

    #[tool(description = "Show model request rewrite syntax and examples.")]
    pub fn rule_spec(&self) -> Result<Value> {
        Ok(self.coordinator()?.store.rule_spec())
    }

    #[tool(description = "Read a model's request rewrite rule and Mod revision.")]
    pub async fn read_rule(&self, args: ModelKey) -> Result<ModelRule> {
        self.read(move |s| s.read_rule(&args.source, &args.model))
            .await
    }

    #[tool(description = "Check a model's request rewrite rule without saving it.")]
    pub async fn validate_rule(&self, args: ModelRule) -> Result<()> {
        self.read(move |s| s.validate_rule(&args)).await
    }

    #[tool(description = "Preview a request rewrite without contacting the provider.")]
    pub async fn preview_rule(&self, args: RuleExample) -> Result<RulePreview> {
        self.read(move |s| s.preview_rule(&args.change, args.body))
            .await
    }

    #[tool(description = "Set or remove a model's request rewrite rule across all topics.")]
    pub async fn write_rule(&self, args: ModelRule) -> Result<ModInfo> {
        self.change(false, move |s| s.write_rule(args)).await
    }
}
