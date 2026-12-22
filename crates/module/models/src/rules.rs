use crate::catalog::{ProviderFile, is_provider_path};
use module::{Error, ModFiles, ModPackage, ModuleStore, Result};
use rule::{EvalContext, Rule, RuleSet};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::path::Path;

/// Identify a model in an installed Mod
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelKey {
    /// Mod that provides the model
    #[serde(deserialize_with = "module::deserialize_mod_name")]
    pub source: String,
    /// Model name within that Mod
    pub model: String,
}

/// Propose a rule change for one model in a shared Mod
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelRule {
    #[serde(flatten)]
    pub target: ModelKey,
    /// Replacement rule. Pass null to clear the rule. Omitting this field is invalid
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schemars(schema_with = "nullable_rule")]
    pub rule: Option<Rule>,
    /// Mod revision returned by read_rule. Changes since that read invalidate the revision
    pub revision: String,
}

impl fmt::Debug for ModelRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModelRule")
            .field("target", &self.target)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct RulePreview {
    pub before: Value,
    pub after: Value,
}

fn nullable_rule(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    generator.subschema_for::<Option<Rule>>()
}

pub struct ModelEditor<'a> {
    store: &'a ModuleStore,
}

impl<'a> ModelEditor<'a> {
    pub fn new(store: &'a ModuleStore) -> Self {
        Self { store }
    }

    pub fn read_rule(&self, target: ModelKey) -> Result<ModelRule> {
        let files = self.store.read_mod(&target.source)?;
        let (_, mut provider, index) = find_model(&files, &target.model)?;
        Ok(ModelRule {
            target,
            rule: provider.models[index].rule.take(),
            revision: files
                .revision
                .ok_or_else(|| Error::InvalidEdit("missing Mod revision".into()))?,
        })
    }

    fn read_current(&self, change: &ModelRule) -> Result<ModFiles> {
        let files = self.store.read_mod(&change.target.source)?;
        if files.revision.as_ref() != Some(&change.revision) {
            return Err(Error::StaleRevision {
                expected: change.revision.clone(),
                actual: files.revision.unwrap_or_default(),
            });
        }
        Ok(files)
    }

    fn candidate(&self, change: &ModelRule) -> Result<(ai::Model, RuleSet)> {
        let (_, mut provider, index) =
            find_model(&self.read_current(change)?, &change.target.model)?;
        let mut spec = provider.models.swap_remove(index);
        spec.rule = change.rule.clone();
        provider.build_model(&change.target.source, spec)
    }

    pub fn validate_rule(&self, change: &ModelRule) -> Result<()> {
        self.candidate(change).map(|_| ())
    }

    pub fn preview_rule(&self, change: &ModelRule, body: Value) -> Result<RulePreview> {
        let (model, rules) = self.candidate(change)?;
        let context = EvalContext::from(serde_json::to_value(&model)?);
        let mut after = body.clone();
        rules
            .apply(&mut after, &context)
            .map_err(|error| Error::Manifest(format!("rule evaluation failed: {error}")))?;
        Ok(RulePreview {
            before: body,
            after,
        })
    }

    pub fn write_rule(&self, change: ModelRule) -> Result<ModPackage> {
        let mut files = self.read_current(&change)?;
        let (path, mut provider, index) = find_model(&files, &change.target.model)?;
        provider.models[index].rule = change.rule;
        files.files = [(path, serde_json::to_string_pretty(&provider)?)].into();
        self.store.update(files)
    }
}

fn find_model(files: &ModFiles, model: &str) -> Result<(String, ProviderFile, usize)> {
    for (path, text) in &files.files {
        if !is_provider_path(Path::new(path)) {
            continue;
        }
        let file: ProviderFile = serde_json::from_str(text)
            .map_err(|_| Error::Manifest(format!("invalid model provider in {path}")))?;
        if let Some(index) = file.models.iter().position(|entry| entry.name == model) {
            return Ok((path.clone(), file, index));
        }
    }
    Err(Error::InvalidEdit(format!("unknown model {model}")))
}
