use super::files::Resource;
use crate::{Result, scan};
use serde_json::Value;
use std::path::Path;
use url::Url;

const HIDDEN: &str = "<redacted>";
const HIDDEN_URL: &str = "https://redacted.invalid/";

fn sensitive(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace(['-', '_'], "");
    [
        "apikey",
        "authorization",
        "accesstoken",
        "refreshtoken",
        "authtoken",
        "password",
        "secret",
        "privatekey",
        "cookie",
    ]
    .iter()
    .any(|part| key.contains(part))
        || matches!(
            key.as_str(),
            "token" | "auth" | "bearer" | "credential" | "credentials"
        )
}

fn sensitive_url(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
    })
}

pub(super) fn conceal(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            let sensitive_path = fields
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(sensitive);
            let server = fields.contains_key("command");
            for (key, field) in fields {
                if sensitive(key)
                    || (sensitive_path && key == "value")
                    || (server && key == "args")
                    || (key == "endpoint" && field.as_str().is_some_and(|s| s.contains('?')))
                {
                    if !field.is_null() && field.as_str() != Some("") {
                        *field = if key == "args" {
                            serde_json::json!([HIDDEN])
                        } else {
                            Value::String(HIDDEN.into())
                        };
                    }
                } else if key == "command"
                    && field
                        .as_str()
                        .is_some_and(|s| s.split_whitespace().count() > 1)
                {
                    *field = Value::String(HIDDEN.into());
                } else if field.as_str().is_some_and(sensitive_url) {
                    *field = Value::String(HIDDEN_URL.into());
                } else {
                    conceal(field);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(conceal),
        _ => {}
    }
}

fn masks_preserved(input: &Value, visible: &Value) -> bool {
    match input {
        Value::String(s) if s == HIDDEN || s == HIDDEN_URL => input == visible,
        Value::Object(fields) => fields.iter().all(|(k, v)| masks_preserved(v, &visible[k])),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .all(|(i, v)| masks_preserved(v, &visible[i])),
        _ => true,
    }
}

fn restore(value: &mut Value, previous: Option<&Value>, path: &Path) -> Result<()> {
    match value {
        Value::String(s) if s == HIDDEN || s == HIDDEN_URL => {
            let old = previous
                .ok_or_else(|| scan::error(path, "a redacted field needs its original value"))?;
            *value = old.clone();
        }
        Value::Object(fields) => {
            if let Some(key) = previous
                .and_then(|v| v.get("api_key"))
                .filter(|v| v.as_str().is_some_and(|k| !k.is_empty()))
            {
                let candidate = fields.entry("api_key").or_insert(Value::Null);
                if candidate.is_null() || candidate.as_str().is_some_and(|s| s.trim().is_empty()) {
                    *candidate = key.clone();
                }
            }
            for (name, child) in fields {
                let old = previous.and_then(|p| p.get(name));
                if name == "args" && child == &serde_json::json!([HIDDEN]) {
                    *child = old
                        .ok_or_else(|| {
                            scan::error(path, "redacted arguments need an original value")
                        })?
                        .clone();
                } else {
                    restore(child, old, path)?;
                }
            }
        }
        Value::Array(items) => {
            let old = previous.and_then(Value::as_array);
            for (i, item) in items.iter_mut().enumerate() {
                let previous = old.and_then(|items| match item.get("name") {
                    Some(name) => items.iter().find(|v| v.get("name") == Some(name)),
                    None => items.get(i),
                });
                restore(item, previous, path)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_json(path: &Path, kind: Resource) -> bool {
    kind != Resource::Text
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

fn json(path: &Path, text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|e| {
        scan::error(
            path,
            format!("invalid JSON at line {}, column {}", e.line(), e.column()),
        )
    })
}

fn encode(path: &Path, value: &Value) -> Result<String> {
    serde_json::to_string_pretty(value).map_err(|e| scan::error(path, e))
}

pub(super) fn visible(path: &Path, kind: Resource, text: String) -> Result<String> {
    if !is_json(path, kind) {
        return Ok(text);
    }
    let mut value = json(path, &text)?;
    conceal(&mut value);
    encode(path, &value)
}

pub(super) fn prepare(
    path: &Path,
    kind: Resource,
    text: &str,
    previous: Option<&str>,
) -> Result<Option<String>> {
    if !is_json(path, kind) {
        return Ok((previous != Some(text)).then(|| text.to_owned()));
    }
    let input = json(path, text)?;
    let mut value = input.clone();
    let previous = previous.map(|input| json(path, input)).transpose()?;
    restore(&mut value, previous.as_ref(), path)?;
    if let Some(old) = &previous {
        if kind == Resource::Provider
            && let Some(key) = old["api_key"].as_str().filter(|s| !s.is_empty())
            && ["base_url", "endpoint"].iter().any(|name| {
                old[name].as_str().unwrap_or_default() != value[name].as_str().unwrap_or_default()
            })
            && value["api_key"]
                .as_str()
                .is_none_or(|candidate| candidate.trim() == key.trim())
        {
            return Err(scan::error(
                path,
                "provide a new API key when changing the destination of a stored credential",
            ));
        }
        let mut visible = value.clone();
        conceal(&mut visible);
        if !masks_preserved(&input, &visible) {
            return Err(scan::error(
                path,
                "a redacted field cannot be moved into a public value",
            ));
        }
    }
    if previous.as_ref() == Some(&value) {
        return Ok(None);
    }
    if previous.is_none() {
        return Ok(Some(text.to_owned()));
    }
    encode(path, &value).map(Some)
}
