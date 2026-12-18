use super::{ModError, Result, scan};
use ai::{AdapterType, Model};
use rule::RuleSet;
use serde::{Deserialize, Deserializer, de};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::Path;
use utils::name::{is_name, is_name_char};

const NAME_MAX: usize = 32;
const MODEL_EXT: &str = "json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderFile {
    provider: String,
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
    #[serde(default, deserialize_with = "context_window")]
    context_window: Option<String>,
    #[serde(default)]
    config: Option<Map<String, Value>>,
    #[serde(default)]
    rule: Option<Value>,
}

fn context_window<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        Value::Number(n) if n.as_u64().is_some_and(|n| n > 0) => Ok(Some(n.to_string())),
        _ => Err(de::Error::custom(
            "context_window must be a string or a positive integer",
        )),
    }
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

pub(crate) fn compile_rule(value: &Value) -> Result<(String, RuleSet)> {
    let rules = match value {
        Value::Array(_) => value.to_string(),
        Value::Object(fields) if fields.len() == 1 && value["rules"].is_array() => {
            value["rules"].to_string()
        }
        Value::Object(_) => format!("[{value}]"),
        _ => {
            return Err(scan::error(
                Path::new("rule"),
                "expected an operation or array of operations",
            ));
        }
    };
    let compiled =
        RuleSet::from_json(&rules).map_err(|error| scan::error(Path::new("rule"), error))?;
    Ok((rules, compiled))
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
    let provider = file.provider;
    if !is_name(&provider) || provider.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(scan::error(path, "invalid provider ID"));
    }

    let mut models = Vec::with_capacity(file.models.len());
    for model in file.models {
        if !name_ok(&model.name) {
            return Err(scan::error(
                path,
                format!("invalid model name {:?}", model.name),
            ));
        }
        let rule_str = model
            .rule
            .as_ref()
            .map(compile_rule)
            .transpose()
            .map_err(|error| ModError::Rule {
                path: path.display().to_string(),
                reason: format!("model {}: {error}", model.name),
            })?
            .map(|(text, _)| text);
        models.push(Model {
            source: mod_name.to_owned(),
            provider: provider.clone(),
            description: model
                .description
                .unwrap_or_else(|| format!("{provider}/{}", model.name)),
            name: model.name,
            adapter: file.adapter,
            base_url: file.base_url.clone(),
            api_key: file.api_key.clone(),
            endpoint: file.endpoint.clone(),
            context_window: if file.adapter.is_llm() {
                model.context_window
            } else {
                None
            },
            config: model.config,
            rule_str,
        });
    }
    Ok(models)
}

fn name_ok(value: &str) -> bool {
    value.len() <= NAME_MAX
        && !value.is_empty()
        && value.chars().all(|c| c == '.' || is_name_char(c))
}

#[cfg(test)]
mod tests {
    use super::parse;
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn provider_is_shared_by_all_models_and_independent_of_path_and_mod() {
        let file = json!({
            "provider":"custom_id", "adapter":"openai_responses",
            "base_url":"https://api.openai.com/v1", "api_key":"key",
            "models":[{"name":"first"},{"name":"second","description":"custom"}]
        });
        let path = Path::new("deepseek.json");
        let models = parse(path, "quickstart", &file.to_string()).unwrap();
        for model in &models {
            assert_eq!(model.source, "quickstart");
            let context = json!(model);
            assert_eq!(context["provider"], "custom_id");
            assert!(context.get("api_key").is_none());
        }
        assert_eq!(models[0].description, "custom_id/first");
        assert_eq!(models[1].description, "custom");
    }

    #[test]
    fn provider_ids_accept_custom_names_and_reject_invalid_values() {
        let mut file = json!({
            "adapter":"openai_completion", "base_url":"url", "api_key":"key",
            "models":[{"name":"chat"}]
        });
        let path = Path::new("custom.json");
        let missing = parse(path, "quickstart", &file.to_string()).unwrap_err();
        assert!(missing.to_string().contains("missing field `provider`"));
        for id in ["My_Host-2", "_private", "-local", "A", "_1", "-2"] {
            file["provider"] = json!(id);
            let models = parse(path, "quickstart", &file.to_string()).unwrap();
            assert!(models.iter().all(|model| model.provider == id));
        }
        for invalid in ["", "1host", "9", "a b", "a/b", "a.b", "中文", "a１"] {
            file["provider"] = json!(invalid);
            assert!(
                parse(path, "quickstart", &file.to_string()).is_err(),
                "{invalid:?}"
            );
        }
        for invalid in [json!(null), json!(1)] {
            file["provider"] = invalid;
            assert!(parse(path, "quickstart", &file.to_string()).is_err());
        }
    }

    #[test]
    fn context_window_preserves_llm_metadata_without_changing_request_config() {
        let mut provider = json!({
            "provider":"test_host", "adapter":"openai_responses", "base_url":"url", "api_key":"key",
            "models":[
                {"name":"short", "context_window":"128Kb", "config":{"stream":true}},
                {"name":"long", "context_window":1000000},
                {"name":"optional", "context_window":null},
                {"name":"missing"}
            ]
        });
        let path = Path::new("provider.json");
        let models = parse(path, "demo", &provider.to_string()).unwrap();
        assert_eq!(models[0].context_window.as_deref(), Some("128Kb"));
        assert_eq!(
            models[0].config.as_ref(),
            json!({"stream":true}).as_object()
        );
        assert_eq!(models[1].context_window.as_deref(), Some("1000000"));
        assert!(models[1].config.is_none());
        assert!(models[2].context_window.is_none());
        assert!(models[3].context_window.is_none());

        provider["adapter"] = json!("deepseek_ocr");
        let models = parse(path, "demo", &provider.to_string()).unwrap();
        assert!(models.iter().all(|model| model.context_window.is_none()));
    }

    #[test]
    fn context_window_rejects_nonpositive_or_noninteger_numbers_and_other_types() {
        for invalid in [
            json!(0),
            json!(-1),
            json!(2.5),
            json!(false),
            json!({}),
            json!([]),
        ] {
            let provider = json!({
                "provider":"test_host", "adapter":"openai_completion", "base_url":"url", "api_key":"key",
                "models":[{"name":"chat", "context_window":invalid}]
            });
            let error =
                parse(Path::new("provider.json"), "demo", &provider.to_string()).unwrap_err();
            assert!(error.to_string().contains("context_window"), "{error}");
        }
    }
}
