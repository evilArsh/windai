use super::EvalContext;
use super::error::Result;
use super::path;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone)]
pub enum Arg {
    Literal(Value),
    Variable(String),
}

/// Use one operator per object. Comparisons treat strings starting with $ as variables.
/// Use $value for the current root and $ctx.key for a context entry. Missing variables resolve to null
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    /// Match equal JSON values without converting types
    Eq(
        /// Two operands, each a JSON literal or a variable such as $value.role
        [Value; 2],
    ),
    /// Match unequal JSON values without converting types
    Neq(
        /// Two operands, each a JSON literal or a variable such as $value.role
        [Value; 2],
    ),
    /// Match an existing field even when its value is null
    Exists(
        /// Dot-separated key path relative to the current root, without a $value prefix
        String,
    ),
    /// Require every condition to match
    And(
        /// Tests stop at the first failure. An empty list matches
        Vec<Condition>,
    ),
    /// Require at least one condition to match
    Or(
        /// Tests stop at the first match. An empty list never matches
        Vec<Condition>,
    ),
    /// Invert the result of a test
    Not(
        /// One condition evaluated against the same root and context
        Box<Condition>,
    ),
}

impl From<Condition> for CompiledCond {
    fn from(value: Condition) -> Self {
        match value {
            Condition::Eq([a, b]) => Self::Eq(parse_arg(a), parse_arg(b)),
            Condition::Neq([a, b]) => Self::Neq(parse_arg(a), parse_arg(b)),
            Condition::Exists(path) => Self::Exists(path::segments(&path)),
            Condition::And(items) => Self::And(items.into_iter().map(Self::from).collect()),
            Condition::Or(items) => Self::Or(items.into_iter().map(Self::from).collect()),
            Condition::Not(cond) => Self::Not(Box::new(Self::from(*cond))),
        }
    }
}

#[derive(Debug, Clone)]
pub enum CompiledCond {
    Eq(Arg, Arg),
    Neq(Arg, Arg),
    Exists(Vec<String>),
    And(Vec<CompiledCond>),
    Or(Vec<CompiledCond>),
    Not(Box<CompiledCond>),
}

impl CompiledCond {
    pub fn eval(&self, body: &Value, ctx: &super::EvalContext) -> Result<bool> {
        match self {
            CompiledCond::Eq(a, b) => {
                let va = resolve_arg(a, body, ctx);
                let vb = resolve_arg(b, body, ctx);
                Ok(va == vb)
            }
            CompiledCond::Neq(a, b) => {
                let va = resolve_arg(a, body, ctx);
                let vb = resolve_arg(b, body, ctx);
                Ok(va != vb)
            }
            CompiledCond::Exists(segs) => Ok(match path::get(body, segs) {
                Ok(v) => v.is_some(),
                Err(_) => false,
            }),
            CompiledCond::And(conds) => {
                for c in conds {
                    if !c.eval(body, ctx)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            CompiledCond::Or(conds) => {
                for c in conds {
                    if c.eval(body, ctx)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            CompiledCond::Not(cond) => cond.eval(body, ctx).map(|b| !b),
        }
    }
}

fn parse_arg(value: Value) -> Arg {
    match value {
        Value::String(name) if name.starts_with('$') => Arg::Variable(name),
        value => Arg::Literal(value),
    }
}

fn resolve_arg(arg: &Arg, body: &Value, ctx: &EvalContext) -> Value {
    match arg {
        Arg::Literal(v) => v.clone(),
        Arg::Variable(name) => {
            if name == "$value" {
                return body.clone();
            }
            if let Some(rest) = name.strip_prefix("$value.")
                && let Ok(Some(value)) = path::get(body, &path::segments(rest))
            {
                return value.clone();
            }
            if let Some(rest) = name.strip_prefix("$ctx.")
                && let Some(v) = ctx.get(rest)
            {
                return v.clone();
            }
            Value::Null
        }
    }
}
