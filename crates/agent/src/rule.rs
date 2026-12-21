use crate::error::{CoreError, Result};
use ai::{Body, Model};
use rule::{EvalContext, RuleSet};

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

pub(crate) fn apply_rules_to_body(
    rules: &RuleSet,
    context: &EvalContext,
    body: &mut Body,
) -> Result<()> {
    if let Body::Json(value) = body {
        rules.apply(value, context).map_err(denied)?;
    }
    Ok(())
}

pub(crate) fn rules_of(model: &Model) -> Result<Option<RuleSet>> {
    model
        .rule_str
        .as_deref()
        .map(str::trim)
        .map(RuleSet::from_json)
        .transpose()
        .map_err(|error| {
            CoreError::Denied(format!(
                "invalid rules for {}/{}: {error}",
                model.source, model.name
            ))
        })
}

fn denied(error: rule::Error) -> CoreError {
    CoreError::Denied(error.to_string())
}
