use ai::{AdapterType, Model};
use module::{
    ActiveView, ModPackage, ResourceDescriptor, ResourceDiagnostic, ResourceKey, ResourceProvider,
    ResourceSnapshot, ResourceTypeId,
};
use rule::{Rule, RuleSet};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use utils::name::{is_model_name, is_name};

const ROOT: &str = "models";

#[derive(Clone, Debug, Default)]
pub struct ModelCatalog {
    models: BTreeMap<String, Model>,
}

impl ModelCatalog {
    pub fn get(&self, name: &str) -> Option<&Model> {
        self.models.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Model> {
        self.models.values()
    }

    pub fn len(&self) -> usize {
        self.models.len()
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }
}

pub fn resource_type() -> ResourceTypeId {
    ResourceTypeId::new(ROOT).expect("models is a valid resource type")
}

pub fn provider() -> Arc<dyn ResourceProvider> {
    Arc::new(ModelsProvider)
}

pub fn iter(view: &ActiveView) -> impl Iterator<Item = &Model> {
    view.modules()
        .filter_map(|(id, _)| view.catalog::<ModelCatalog>(id, &resource_type()))
        .flat_map(ModelCatalog::iter)
}

pub fn get<'a>(view: &'a ActiveView, key: &ResourceKey) -> Option<&'a Model> {
    if key.resource_type != resource_type() {
        return None;
    }
    view.catalog::<ModelCatalog>(&key.mod_id, &resource_type())?
        .get(&key.local_id)
}

/// Connection settings shared by all models in one provider file
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderFile {
    /// Provider ID for rules. Use ASCII letters, digits, underscores or hyphens and do not start with a digit
    pub provider: String,
    /// Protocol used to send requests and interpret responses
    pub adapter: AdapterType,
    /// Service URL including any common path prefix, before the adapter endpoint
    pub base_url: String,
    /// Credential shared by these models. An empty string makes them unavailable for calls
    pub api_key: String,
    /// Path appended to base_url. Omit or leave empty to use the adapter default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Models to register in this Mod. Omission registers none
    #[serde(default)]
    pub models: Vec<ProviderModel>,
}

/// Settings for one model on the shared provider connection
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderModel {
    /// Unique within the Mod. Use 1 to 32 ASCII letters, digits, underscores, hyphens or periods
    pub name: String,
    /// Help callers choose this model. Defaults to the provider ID and model name separated by /
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Advertised token capacity for language models. Ignored for OCR
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<ContextWindow>,
    /// Default request parameters. Topic settings can override individual keys
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Map<String, Value>>,
    /// Rewrite the JSON request before sending it. Omit or use null to leave it unchanged
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<Rule>,
}

/// Context capacity reported as a label or a token count
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ContextWindow {
    /// Display the supplied label verbatim, for example 128k
    Text(String),
    /// Specify an exact positive number of tokens
    Tokens(NonZeroU64),
}

impl From<ContextWindow> for String {
    fn from(window: ContextWindow) -> Self {
        match window {
            ContextWindow::Text(value) => value,
            ContextWindow::Tokens(tokens) => tokens.to_string(),
        }
    }
}

pub fn provider_path(index: usize) -> String {
    if index <= 1 {
        format!("{ROOT}/provider.json")
    } else {
        format!("{ROOT}/provider-{index}.json")
    }
}

impl ProviderFile {
    pub(crate) fn build_model(
        &self,
        source: &module::ModId,
        spec: ProviderModel,
    ) -> module::Result<(Model, RuleSet)> {
        let name = spec.name;
        if !is_model_name(&name) {
            return Err(module::Error::Manifest(format!(
                "invalid model name {name:?}"
            )));
        }
        let (rule_str, rules) = match spec.rule {
            Some(rule) => {
                let compiled = rule.compile().map_err(|error| {
                    module::Error::Manifest(format!("model {name} has an invalid rule: {error}"))
                })?;
                (Some(serde_json::to_string(rule.operations())?), compiled)
            }
            None => (None, RuleSet::new()),
        };
        let model = Model {
            source: source.to_string(),
            provider: self.provider.clone(),
            description: spec
                .description
                .unwrap_or_else(|| format!("{}/{name}", self.provider)),
            name,
            adapter: self.adapter,
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            endpoint: self.endpoint.clone(),
            context_window: if self.adapter.is_llm() {
                spec.context_window.map(Into::into)
            } else {
                None
            },
            config: spec.config,
            rule_str,
        };
        Ok((model, rules))
    }
}

struct ModelsProvider;

impl ResourceProvider for ModelsProvider {
    fn resource_type(&self) -> ResourceTypeId {
        resource_type()
    }

    fn default_root(&self) -> &'static str {
        ROOT
    }

    fn load(&self, package: &ModPackage) -> ResourceSnapshot {
        let root = package.resource_dir(ROOT);
        if !root.exists() {
            return ResourceSnapshot::absent();
        }
        if !root.is_dir() {
            return ResourceSnapshot::failed(vec![diagnostic(
                package,
                root,
                "models resource root is not a directory",
            )]);
        }
        let mut paths = Vec::new();
        if let Err(error) = collect_json(&root, &mut paths) {
            return ResourceSnapshot::failed(vec![diagnostic(package, root, error.to_string())]);
        }
        paths.sort();
        let mut models = BTreeMap::new();
        let mut digest = Sha256::new();
        for path in paths {
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) => {
                    return ResourceSnapshot::failed(vec![diagnostic(
                        package,
                        path,
                        format!("cannot read model provider: {error}"),
                    )]);
                }
            };
            let relative = path.strip_prefix(package.root()).unwrap_or(&path);
            digest.update(relative.to_string_lossy().as_bytes());
            digest.update([0]);
            digest.update(text.as_bytes());
            let mut file = match serde_json::from_str::<ProviderFile>(&text) {
                Ok(file) => file,
                Err(_error) => {
                    return ResourceSnapshot::failed(vec![diagnostic(
                        package,
                        path,
                        "invalid model provider JSON",
                    )]);
                }
            };
            if let Err(reason) = validate_provider(&file) {
                return ResourceSnapshot::failed(vec![diagnostic(package, path, reason)]);
            }
            for spec in std::mem::take(&mut file.models) {
                let model = match file.build_model(package.id(), spec) {
                    Ok((model, _)) => model,
                    Err(error) => {
                        return ResourceSnapshot::failed(vec![diagnostic(
                            package,
                            path,
                            error.to_string(),
                        )]);
                    }
                };
                let name = model.name.clone();
                if models.insert(name.clone(), model).is_some() {
                    return ResourceSnapshot::failed(vec![diagnostic(
                        package,
                        path,
                        format!("duplicate model {name}"),
                    )]);
                }
            }
        }
        let catalog = ModelCatalog { models };
        let descriptors = catalog
            .iter()
            .map(|model| {
                let key =
                    ResourceKey::new(package.id().clone(), resource_type(), model.name.clone())
                        .expect("model names are non-empty");
                ResourceDescriptor::new(key, model.name.clone(), Some(model.description.clone()))
            })
            .collect();
        ResourceSnapshot::loaded(
            Some(format!("{:x}", digest.finalize())),
            descriptors,
            Some(Arc::new(catalog)),
        )
    }

    fn owns(&self, relative: &Path) -> bool {
        is_provider_path(relative)
    }
}

fn collect_json(root: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_json(&path, out)?;
        } else if metadata.is_file() && is_json(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn validate_provider(file: &ProviderFile) -> std::result::Result<(), String> {
    if !valid_provider_name(&file.provider) {
        return Err(format!("invalid provider ID {:?}", file.provider));
    }
    if file.base_url.trim().is_empty() {
        return Err("base_url must not be empty".into());
    }
    Ok(())
}

fn valid_provider_name(value: &str) -> bool {
    !value.starts_with(|character: char| character.is_ascii_digit()) && is_name(value)
}

pub(crate) fn is_provider_path(path: &Path) -> bool {
    path.starts_with(ROOT) && is_json(path)
}

fn is_json(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

fn diagnostic(
    package: &ModPackage,
    path: impl Into<PathBuf>,
    reason: impl Into<String>,
) -> ResourceDiagnostic {
    ResourceDiagnostic::new(package.id().clone(), resource_type(), path, reason)
}
