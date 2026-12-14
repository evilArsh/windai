use super::{Result, scan};
use ai::{AdapterType, Model};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::Path;
use utils::name::is_name_char;

const NAME_MAX: usize = 32;
const MODEL_EXT: &str = "json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderFile {
    adapter: AdapterType,
    base_url: String,
    api_key: String,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    models: Vec<ProviderModel>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderModel {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    config: Option<Map<String, Value>>,
    #[serde(default)]
    rule: Option<Value>,
}

pub(crate) fn scan(root: &Path, mod_name: &str, inputs: &mut scan::Inputs) -> Result<Vec<Model>> {
    let mut specs = Vec::new();
    let mut seen = HashSet::new();
    scan::files(root, inputs, is_model, |path, text| {
        for spec in parse(path, mod_name, &text)? {
            if !seen.insert(spec.name.clone()) {
                return Err(scan::error(path, format!("duplicate model {}", spec.name)));
            }
            specs.push(spec);
        }
        Ok(())
    })?;
    Ok(specs)
}

fn is_model(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case(MODEL_EXT))
}

fn parse(path: &Path, mod_name: &str, raw: &str) -> Result<Vec<Model>> {
    let file: ProviderFile = serde_json::from_str(raw).map_err(|error| {
        scan::error(
            path,
            format!("the provider file does not match its shape: {error}"),
        )
    })?;
    if file.base_url.is_empty() {
        return Err(scan::error(path, "base_url must not be empty"));
    }
    let provider = path
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("provider")
        .to_owned();

    for model in &file.models {
        if !name_ok(&model.name) {
            return Err(scan::error(
                path,
                format!("invalid model name {:?}", model.name),
            ));
        }
        if model
            .rule
            .as_ref()
            .is_some_and(|value| !value.is_object() && !value.is_array())
        {
            return Err(scan::error(
                path,
                "expected a rule object or an array of rules",
            ));
        }
    }
    Ok(file
        .models
        .into_iter()
        .map(|model| Model {
            source: mod_name.to_owned(),
            description: model
                .description
                .unwrap_or_else(|| format!("{provider}/{}", model.name)),
            name: model.name,
            adapter: file.adapter,
            base_url: file.base_url.clone(),
            api_key: file.api_key.clone(),
            endpoint: file.endpoint.clone(),
            config: model.config,
            rule_str: model.rule.map(|value| match value {
                Value::Array(_) => value.to_string(),
                single => Value::Array(vec![single]).to_string(),
            }),
        })
        .collect())
}

fn name_ok(value: &str) -> bool {
    value.len() <= NAME_MAX
        && !value.is_empty()
        && value.chars().all(|c| c == '.' || is_name_char(c))
}
