use crate::error::{CoreError, Result};
use ai::{Body, Model};
use rule::{EvalContext, RuleSet};
use serde_json::Value;

/// Build the `$ctx` context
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

pub(crate) fn apply_rules_to_body(
    rules: &RuleSet,
    context: &EvalContext,
    body: &mut Body,
) -> Result<()> {
    if let Body::Json(value) = body {
        apply_rules(rules, value, context)?;
    }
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

/// A compilation failure only logs a warning, the rules are dropped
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

fn denied(error: rule::Error) -> CoreError {
    CoreError::Denied(error.to_string())
}
