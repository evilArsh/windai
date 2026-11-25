use crate::error::{CoreError, Result};
use serde_json::Value;
use wind_ai::{Content, Model};
use wind_rule::{EvalContext, RuleSet};

/// 注入 `$ctx` 上下文
pub(crate) fn context_of(model: &Model) -> EvalContext {
    match serde_json::to_value(model) {
        Ok(value) => EvalContext::from(value),
        Err(error) => {
            log::warn!("[rules] model {} has no context: {error}", model.name);
            EvalContext::new()
        }
    }
}

pub(crate) fn apply_rules(
    rules: &RuleSet,
    body: &mut serde_json::Value,
    context: &EvalContext,
) -> Result<()> {
    rules.apply(body, context).map_err(denied)
}

pub(crate) fn apply_rules_to_content(
    rules: &RuleSet,
    model: &Model,
    content: &mut Vec<Content>,
) -> Result<()> {
    let mut body = serde_json::to_value(&*content)
        .map_err(|error| CoreError::Denied(format!("ocr content is not serializable: {error}")))?;
    apply_rules(rules, &mut body, &context_of(model))?;
    *content = serde_json::from_value(body)
        .map_err(|error| CoreError::Denied(format!("rewritten ocr content is invalid: {error}")))?;
    Ok(())
}

pub(crate) fn compile_rules(rule_str: &str) -> Result<RuleSet> {
    let value: Value = serde_json::from_str(rule_str)
        .map_err(|error| CoreError::Denied(format!("rules are not valid JSON: {error}")))?;
    if !value.is_array() {
        return Err(CoreError::Denied("rules must be a JSON array".to_string()));
    }
    RuleSet::from_json(rule_str).map_err(denied)
}

/// 编译失败只记警告，规则集缺省
pub(crate) fn rules_of(model: &Model) -> Option<RuleSet> {
    let rule_str = model.rule_str.as_deref()?.trim();
    if rule_str.is_empty() {
        return None;
    }
    match compile_rules(rule_str) {
        Ok(rules) => Some(rules),
        Err(error) => {
            log::warn!("[rules] ignore the rules of model {}: {error}", model.name);
            None
        }
    }
}

fn denied(error: wind_rule::Error) -> CoreError {
    CoreError::Denied(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{apply_rules_to_content, compile_rules, context_of, rules_of};
    use serde_json::{Value, json};
    use wind_ai::{AdapterType, Content, Model};

    fn model() -> Model {
        model_with(Some("[]"))
    }

    fn model_with(rule_str: Option<&str>) -> Model {
        Model {
            config: json!({"stream": true}).as_object().cloned(),
            rule_str: rule_str.map(str::to_string),
            ..Model::new(
                "deepseek-chat",
                AdapterType::OpenAICompletion,
                "https://api.deepseek.com",
                "sk-secret",
            )
        }
    }

    #[test]
    fn the_context_carries_every_model_field_except_the_api_key() {
        let context = context_of(&model());
        assert_eq!(context.get("name"), Some(&json!("deepseek-chat")));
        assert_eq!(context.get("adapter"), Some(&json!("openai_completion")));
        assert_eq!(
            context.get("base_url"),
            Some(&json!("https://api.deepseek.com"))
        );
        assert_eq!(context.get("endpoint"), Some(&Value::Null));
        assert_eq!(context.get("config"), Some(&json!({"stream": true})));
        assert_eq!(context.get("rule_str"), Some(&json!("[]")));
        assert_eq!(context.get("api_key"), None);
    }

    #[test]
    fn a_compiled_rule_rewrites_the_body() {
        let rules = compile_rules(r#"[{"type": "remove", "path": "reasoning_content"}]"#)
            .expect("compile the rules");
        let mut body = json!({"model": "deepseek-chat", "reasoning_content": "kept"});
        super::apply_rules(&rules, &mut body, &context_of(&model())).expect("apply the rules");
        assert_eq!(body, json!({"model": "deepseek-chat"}));
    }

    #[test]
    fn rules_that_are_not_an_array_are_refused() {
        for rule_str in [
            r#"{"rules": []}"#,
            r#"{"type": "remove", "path": "x"}"#,
            "1",
        ] {
            let error = compile_rules(rule_str).expect_err("refuse the rules");
            assert!(error.to_string().contains("JSON array"), "{error}");
        }
        assert!(compile_rules("not json").is_err());
    }

    #[test]
    fn a_rule_string_is_compiled_unless_it_is_blank_or_broken() {
        assert!(rules_of(&model_with(None)).is_none());
        assert!(rules_of(&model_with(Some(" "))).is_none());
        assert!(rules_of(&model_with(Some("nope"))).is_none());
        assert!(rules_of(&model()).is_some());
    }

    #[test]
    fn a_rule_rewrites_the_ocr_content_array() {
        let rules = compile_rules(
            r#"[{"type": "for_each", "then": [
                 {"type": "when", "cond": {"eq": ["$value.kind", "file"]},
                  "then": [{"type": "set", "path": "source", "value": "/data/in.pdf"}]}]}]"#,
        )
        .expect("compile the rules");
        let mut content = vec![
            Content::new_text("read it"),
            Content::new_file_source("/tmp/a.pdf"),
        ];
        apply_rules_to_content(&rules, &model(), &mut content).expect("rewrite the content");
        assert_eq!(content[0], Content::new_text("read it"));
        assert!(matches!(
            &content[1],
            Content::File {
                source: Some(source),
                ..
            } if source == "/data/in.pdf"
        ));
    }

    #[test]
    fn a_rule_can_clear_the_content_array() {
        let rules = compile_rules(r#"[{"type": "set", "path": "$", "value": []}]"#).unwrap();
        let mut content = vec![Content::new_text("read it")];
        apply_rules_to_content(&rules, &model(), &mut content).unwrap();
        assert!(content.is_empty());
    }

    #[test]
    fn invalid_rewritten_content_leaves_the_original_unchanged() {
        for value in [json!({}), json!(null), json!([{"kind": "unknown"}])] {
            let rules = compile_rules(
                &json!([
                    {"type": "set", "path": "$", "value": value}
                ])
                .to_string(),
            )
            .unwrap();
            let mut content = vec![Content::new_text("read it")];
            let error = apply_rules_to_content(&rules, &model(), &mut content).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("rewritten ocr content is invalid"),
                "{error}"
            );
            assert_eq!(content, vec![Content::new_text("read it")]);
        }
    }

    #[test]
    fn a_failed_rule_leaves_the_original_content_unchanged() {
        let rules = compile_rules(
            r#"[
            {"type": "for_each", "then": [
                {"type": "set", "path": "text", "value": "changed"},
                {"type": "remove", "path": "$"}
            ]}
        ]"#,
        )
        .unwrap();
        let mut content = vec![Content::new_text("read it")];
        let error = apply_rules_to_content(&rules, &model(), &mut content).unwrap_err();
        assert!(
            error.to_string().contains("cannot remove the root"),
            "{error}"
        );
        assert_eq!(content, vec![Content::new_text("read it")]);
    }
}
