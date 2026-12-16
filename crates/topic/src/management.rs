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

#[derive(Deserialize, JsonSchema, Debug, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct ModName {
    pub name: String,
}

#[derive(Deserialize, JsonSchema, Debug, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct ModelKey {
    pub source: String,
    pub model: String,
}

#[derive(Deserialize, JsonSchema, Debug, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct RuleExample {
    pub change: ModelRule,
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
    #[tool(
        description = "Show Mod format, field meanings, defaults, resource directories and working examples. Use before creating Mods."
    )]
    pub fn mod_spec(&self) -> Result<Value> {
        Ok(self.coordinator()?.store.mod_spec())
    }

    #[tool(description = "List all installed Mods, including those disabled in this topic.")]
    pub fn list_mods(&self) -> Result<Vec<ModInfo>> {
        Ok(self.coordinator()?.store.list())
    }

    #[tool(
        description = "Inspect Mod scan failures by relative path, including whether the last valid package is still active."
    )]
    pub fn diagnostics(&self) -> Result<Vec<module::ModDiagnostic>> {
        Ok(self.coordinator()?.store.diagnostics())
    }

    #[tool(description = "Read a Mod and revision for editing. Keep secret placeholders intact.")]
    pub async fn read_mod(&self, args: ModName) -> Result<ModFiles> {
        self.read(move |s| s.read_mod(&args.name)).await
    }

    #[tool(
        description = "Validate a proposed install or update without publishing. Review affected files and available models."
    )]
    pub async fn preview_mod(&self, args: ModFiles) -> Result<ModPreview> {
        self.read(move |s| s.preview_mod(&args)).await
    }

    #[tool(
        description = "Install a new Mod. Pass complete files without a revision. Enable it separately for this topic."
    )]
    pub async fn install(&self, args: ModFiles) -> Result<ModInfo> {
        self.change(false, move |s| s.install(args)).await
    }

    #[tool(
        description = "Update shared Mod files with the revision from read_mod. Affects every topic using the Mod."
    )]
    pub async fn update(&self, args: ModFiles) -> Result<ModInfo> {
        self.change(false, move |s| s.update(args)).await
    }

    #[tool(
        description = "Rescan installed Mods and retry failed MCP services. Does not change per-topic selections."
    )]
    pub async fn rescan(&self) -> Result<Vec<ModInfo>> {
        self.change(true, |s| {
            s.rescan()?;
            Ok(s.list())
        })
        .await
    }

    #[tool(
        description = "Explain model request rewrite rules, paths, operations, expressions and conditions with examples."
    )]
    pub fn rule_spec(&self) -> Result<Value> {
        Ok(self.coordinator()?.store.rule_spec())
    }

    #[tool(description = "Read a shared model rule and revision. Source is the Mod name.")]
    pub async fn read_rule(&self, args: ModelKey) -> Result<ModelRule> {
        self.read(move |s| s.read_rule(&args.source, &args.model))
            .await
    }

    #[tool(
        description = "Validate an ordered request rewrite rule with the runtime compiler. No write."
    )]
    pub async fn validate_rule(&self, args: ModelRule) -> Result<()> {
        self.read(move |s| s.validate_rule(&args)).await
    }

    #[tool(
        description = "Preview a model rule against a sample JSON body. Does not make a provider request."
    )]
    pub async fn preview_rule(&self, args: RuleExample) -> Result<RulePreview> {
        self.read(move |s| s.preview_rule(&args.change, args.body))
            .await
    }

    #[tool(
        description = "Create or replace a shared model rule using read_rule revision. Set rule to null to delete. All topics using this model are affected."
    )]
    pub async fn write_rule(&self, args: ModelRule) -> Result<ModInfo> {
        self.change(false, move |s| s.write_rule(args)).await
    }
}
