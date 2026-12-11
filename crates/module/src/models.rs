use crate::error::{ModError, Result};
use ai::{AdapterType, Model};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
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
    rule: Option<Map<String, Value>>,
}

pub(crate) fn scan(root: &Path, mod_name: &str) -> Vec<Model> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            log::warn!(
                "cannot read the model directory {}: {error}",
                root.display()
            );
            return Vec::new();
        }
    };

    let mut files: Vec<_> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(OsStr::to_str)
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(MODEL_EXT))
        })
        .collect();
    files.sort();

    let mut specs = Vec::new();
    let mut seen = HashSet::new();
    for path in files {
        match from_file(&path, mod_name) {
            Ok(models) => {
                for spec in models {
                    if !seen.insert(spec.name.clone()) {
                        log::warn!(
                            "duplicate model {} in {}, skipped",
                            spec.name,
                            path.display()
                        );
                        continue;
                    }
                    specs.push(spec);
                }
            }
            Err(error) => log::warn!("cannot read the model file {}: {error}", path.display()),
        }
    }
    specs
}

fn from_file(path: &Path, mod_name: &str) -> Result<Vec<Model>> {
    let raw = fs::read_to_string(path).map_err(|error| ModError::Resource {
        path: path.display().to_string(),
        reason: error.to_string(),
    })?;
    let file: ProviderFile = serde_json::from_str(&raw).map_err(|error| ModError::Resource {
        path: path.display().to_string(),
        reason: format!("the provider file does not match its shape: {error}"),
    })?;
    if file.base_url.is_empty() {
        return Err(ModError::Resource {
            path: path.display().to_string(),
            reason: "base_url must not be empty".into(),
        });
    }
    let provider = path
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("provider")
        .to_owned();

    Ok(file
        .models
        .into_iter()
        .filter(|model| {
            let ok = name_ok(&model.name);
            if !ok {
                log::warn!("invalid model name {:?} in {}", model.name, path.display());
            }
            ok
        })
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
            rule_str: model.rule.map(|map| Value::Object(map).to_string()),
        })
        .collect())
}

fn name_ok(value: &str) -> bool {
    value.len() <= NAME_MAX
        && !value.is_empty()
        && value.chars().all(|c| c == '.' || is_name_char(c))
}
