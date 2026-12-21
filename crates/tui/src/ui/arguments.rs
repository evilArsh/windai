use serde_json::Value;
use std::borrow::Cow;

pub(super) fn visible_text(raw: &str) -> Cow<'_, str> {
    if raw.trim_start().starts_with(['{', '['])
        && let Ok(value) = serde_json::from_str::<Value>(raw)
    {
        return Cow::Owned(value.to_string());
    }
    Cow::Borrowed(raw)
}

pub(super) fn display_arguments(raw: &str) -> Option<String> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .map(|value| value.to_string())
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
    fn displays_nested_json_patches_and_command_arguments() {
        let params = json!({
            "files": {"models/example.json": r#"{"api_key":"sensitive-value","models":[]}"#},
            "args": ["--token", "sensitive-value", "--path", "/tmp/demo"],
            "rule": [{"path":"headers.authorization","value":"sensitive-value"}],
            "url": "https://example.invalid/?api_key=sensitive-value",
            "password": "sensitive-value",
        });
        let args = params.to_string();
        let shown = display_arguments(&args).unwrap();
        assert!(shown.contains("sensitive-value"));
        assert!(shown.contains("/tmp/demo") && shown.contains("models"));
        assert!(display_arguments(r#"{"api_key":"sensitive-value""#).is_none());
        assert_eq!(visible_text("Task incomplete"), "Task incomplete");
        assert_eq!(
            visible_text("[Task] Read directory"),
            "[Task] Read directory"
        );
        assert_eq!(
            visible_text("run --token sensitive-value"),
            "run --token sensitive-value"
        );
    }
}
