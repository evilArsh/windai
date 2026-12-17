use super::files::{Resource, resource};
use super::{ModFiles, secrets};
use crate::manifest::{MOD_MANIFEST, Manifest};
use crate::{ModInfo, ModuleStore, Result, models, scan};
use rule::{EvalContext, RuleSet};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::path::Path;

/// A model's request rewrite rule
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelRule {
    /// Name of the Mod that provides the model
    pub source: String,
    /// Model name within the Mod
    pub model: String,
    /// One operation, an ordered array of operations, or null to remove the rule
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schemars(required)]
    pub rule: Option<Value>,
    /// Current Mod revision returned by read_rule
    pub revision: String,
}

impl fmt::Debug for ModelRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelRule")
            .field("source", &self.source)
            .field("model", &self.model)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RulePreview {
    pub before: Value,
    pub after: Value,
}

struct Provider {
    path: String,
    data: Value,
    index: usize,
}

impl Provider {
    fn find(files: &ModFiles, model: &str) -> Result<Self> {
        let text = files
            .files
            .get(MOD_MANIFEST)
            .ok_or_else(|| scan::error(Path::new(MOD_MANIFEST), "missing manifest"))?;
        let manifest = Manifest::parse(text)?;
        for (path, text) in &files.files {
            if resource(&manifest, path) != Some(Resource::Provider) {
                continue;
            }
            let data: Value =
                serde_json::from_str(text).map_err(|e| scan::error(Path::new(path), e))?;
            if let Some(index) = data["models"]
                .as_array()
                .and_then(|models| models.iter().position(|m| m["name"] == model))
            {
                return Ok(Self {
                    path: path.clone(),
                    data,
                    index,
                });
            }
        }
        Err(scan::error(
            Path::new("model"),
            format!("unknown model {model} in {}", files.name),
        ))
    }
}

impl ModuleStore {
    pub fn rule_spec(&self) -> Value {
        rule::syntax()
    }

    pub fn read_rule(&self, source: &str, model: &str) -> Result<ModelRule> {
        let files = self.read_mod(source)?;
        let provider = Provider::find(&files, model)?;
        let rule = provider.data["models"][provider.index]
            .get("rule")
            .filter(|r| !r.is_null())
            .cloned();
        let revision = files
            .revision
            .ok_or_else(|| scan::error(Path::new("revision"), "missing mod revision"))?;
        Ok(ModelRule {
            source: source.to_owned(),
            model: model.to_owned(),
            rule,
            revision,
        })
    }

    fn rule_target(&self, change: &ModelRule) -> Result<(ModFiles, Provider)> {
        let files = self.read_mod(&change.source)?;
        if files.revision.as_deref() != Some(&change.revision) {
            return Err(scan::error(
                Path::new("revision"),
                "mod revision changed, read it again",
            ));
        }
        let provider = Provider::find(&files, &change.model)?;
        Ok((files, provider))
    }

    pub fn validate_rule(&self, change: &ModelRule) -> Result<()> {
        self.rule_target(change)?;
        if let Some(value) = &change.rule {
            models::compile_rule(value)?;
        }
        Ok(())
    }

    pub fn preview_rule(&self, change: &ModelRule, mut body: Value) -> Result<RulePreview> {
        self.rule_target(change)?;
        let snapshot = self.snapshot();
        let mut model = snapshot
            .get(&change.source)
            .and_then(|m| m.models.iter().find(|model| model.name == change.model))
            .ok_or_else(|| scan::error(Path::new("model"), "model is no longer loaded"))?
            .clone();
        let rules = match &change.rule {
            Some(value) => {
                let (text, rules) = models::compile_rule(value)?;
                model.rule_str = Some(text);
                rules
            }
            None => {
                model.rule_str = None;
                RuleSet::new()
            }
        };
        let mut context =
            serde_json::to_value(model).map_err(|e| scan::error(Path::new("model"), e))?;
        secrets::conceal(&mut context);
        let mut after = body.clone();
        rules
            .apply(&mut after, &EvalContext::from(context))
            .map_err(|e| scan::error(Path::new("rule"), e))?;
        secrets::conceal(&mut body);
        secrets::conceal(&mut after);
        Ok(RulePreview {
            before: body,
            after,
        })
    }

    pub fn write_rule(&self, change: ModelRule) -> Result<ModInfo> {
        let (mut files, mut provider) = self.rule_target(&change)?;
        let model = provider.data["models"][provider.index]
            .as_object_mut()
            .ok_or_else(|| scan::error(Path::new(&provider.path), "invalid model"))?;
        if let Some(value) = change.rule {
            models::compile_rule(&value)?;
            model.insert("rule".into(), value);
        } else {
            model.remove("rule");
        }
        files.files.clear();
        files.files.insert(provider.path, provider.data.to_string());
        self.update(files)
    }
}
