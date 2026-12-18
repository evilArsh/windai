use serde_json::Value;
use std::borrow::Cow;

const HIDDEN: &str = "[redacted]";

fn sensitive(key: &str) -> bool {
    let key = key.trim().to_ascii_lowercase().replace(['-', '_'], "");
    [
        "apikey",
        "authorization",
        "cookie",
        "password",
        "passwd",
        "secret",
        "token",
        "privatekey",
        "signature",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
}

fn secret_text(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("bearer ")
        || lower.contains("-----begin private key")
        || lower.split_once("://").is_some_and(|(_, rest)| {
            rest.contains('?')
                || rest.contains('#')
                || rest
                    .split('/')
                    .next()
                    .is_some_and(|authority| authority.contains('@'))
        })
        || lower.split_whitespace().any(|part| {
            (part.starts_with("--") && sensitive(part))
                || part
                    .split_once(['=', ':'])
                    .is_some_and(|(key, _)| sensitive(key.trim_matches(['"', '\'', '{'])))
        })
}

pub(super) fn visible_text(raw: &str) -> Cow<'_, str> {
    if raw.trim_start().starts_with(['{', '['])
        && let Ok(mut value) = serde_json::from_str::<Value>(raw)
    {
        redact(&mut value);
        return Cow::Owned(value.to_string());
    }
    if secret_text(raw) {
        return Cow::Borrowed(HIDDEN);
    }
    Cow::Borrowed(raw)
}

pub(super) fn display_arguments(raw: &str) -> Option<String> {
    let mut value = serde_json::from_str(raw).ok()?;
    redact(&mut value);
    Some(value.to_string())
}

pub(super) fn redact(value: &mut Value) {
    mask(value, 0);
}

fn mask(value: &mut Value, depth: usize) {
    match value {
        Value::Object(items) => {
            let secret_path = items
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(sensitive);
            for (key, value) in items {
                if sensitive(key)
                    || (key == "value" && secret_path)
                    || matches!(key.as_str(), "env" | "headers")
                {
                    *value = Value::String(HIDDEN.into());
                } else {
                    mask(value, depth);
                }
            }
        }
        Value::Array(items) => {
            let mut hide_next = false;
            for item in items {
                if hide_next {
                    *item = Value::String(HIDDEN.into());
                    hide_next = false;
                } else {
                    hide_next = item
                        .as_str()
                        .is_some_and(|s| s.starts_with('-') && sensitive(s));
                    mask(item, depth);
                }
            }
        }
        Value::String(text) if text.trim_start().starts_with(['{', '[']) => {
            if depth < 2
                && let Ok(mut nested) = serde_json::from_str::<Value>(text)
            {
                mask(&mut nested, depth + 1);
                *text = nested.to_string();
            } else {
                *text = HIDDEN.into();
            }
        }
        Value::String(text) if secret_text(text) => *text = HIDDEN.into(),
        _ => (),
    }
}

#[cfg(test)]
mod tests {
    use super::{display_arguments, visible_text};
    use serde_json::json;

    #[test]
    fn shows_exec_arguments_only_when_the_streamed_object_is_complete() {
        let args = r#"{"params":{"command":"pwd"}}"#;
        for end in 0..args.len() {
            assert_eq!(display_arguments(&args[..end]), None);
        }
        assert_eq!(display_arguments(args).as_deref(), Some(args));
        assert_eq!(display_arguments("7").as_deref(), Some("7"));
        assert_eq!(
            display_arguments(r#"["a","b"]"#).as_deref(),
            Some(r#"["a","b"]"#)
        );
    }

    #[test]
    fn hides_credentials_in_nested_json_patches_and_command_arguments() {
        let params = json!({
            "files": {"models/example.json": r#"{"api_key":"sensitive-value","models":[]}"#},
            "args": ["--token", "sensitive-value", "--path", "/tmp/demo"],
            "rule": [{"path":"headers.authorization","value":"sensitive-value"}],
            "url": "https://example.invalid/?api_key=sensitive-value",
            "password": "sensitive-value",
        });
        let args = params.to_string();
        let shown = display_arguments(&args).unwrap();
        assert!(!shown.contains("sensitive-value"));
        assert!(shown.contains("/tmp/demo") && shown.contains("models"));
        assert!(display_arguments(r#"{"api_key":"sensitive-value"#).is_none());
        assert_eq!(visible_text("Task incomplete"), "Task incomplete");
        assert_eq!(
            visible_text("[Task] Read directory"),
            "[Task] Read directory"
        );
        assert!(!visible_text("run --token sensitive-value").contains("sensitive-value"));
    }
}
