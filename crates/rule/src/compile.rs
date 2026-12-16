use super::{
    EvalContext,
    cond::CompiledCond,
    error::{Error, Result},
    path,
};
use evalexpr::{self, ContextWithMutableVariables, HashMapContext, Node};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct RuleSet {
    ops: Vec<CompiledOp>,
}

impl RuleSet {
    fn parse(json_str: &str) -> Result<Vec<CompiledOp>> {
        let raw: Value = serde_json::from_str(json_str)
            .map_err(|e| Error::InvalidRule(format!("failed to parse rule JSON: {e}")))?;
        let rules = match raw {
            Value::Array(rules) => rules,
            Value::Object(mut object) => match object.remove("rules") {
                Some(Value::Array(rules)) => rules,
                Some(_) => {
                    return Err(Error::InvalidRule(
                        "the `rules` field must be an array".into(),
                    ));
                }
                None => {
                    return Err(Error::InvalidRule(
                        "rules must be an array or an object holding a `rules` array".into(),
                    ));
                }
            },
            _ => return Err(Error::InvalidRule("rules must be a JSON array".into())),
        };
        let mut ops = Vec::new();
        for raw_op in rules {
            let raw_op: RawOp = serde_json::from_value(raw_op)
                .map_err(|e| Error::InvalidRule(format!("failed to parse rule: {e}")))?;
            compile_op(raw_op, &mut ops)?;
        }
        Ok(ops)
    }
    pub fn new() -> Self {
        Self { ops: vec![] }
    }
    pub fn from_json(json: &str) -> Result<Self> {
        Ok(Self {
            ops: Self::parse(json)?,
        })
    }
    pub fn append_rule_str(&mut self, json: &str) -> Result<()> {
        self.ops.append(&mut Self::parse(json)?);
        Ok(())
    }

    pub fn apply(&self, body: &mut Value, ctx: &EvalContext) -> Result<()> {
        if self.ops.is_empty() {
            return Ok(());
        }
        for op in &self.ops {
            op.exec(body, ctx)?;
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.ops.clear();
    }
}

impl Default for RuleSet {
    fn default() -> Self {
        Self::new()
    }
}

/// # examples
/// ```json
/// [
///   {"kind": "set", "path": "x", "value": 1},
///   {"kind": "remove", "path": "x"},
///   {
///       "kind": "map_value",
///       "path": "reasoning_effort",
///       "mappings": {
///           "medium": {"thinking": {"type": "enabled"}},
///           "high": {"thinking": {"type": "enabled"}}
///       },
///       "default": {"thinking": {"type": "disabled"}},
///       "remove_source": true
///   },
///   {"kind": "compute", "path": "max_tokens", "expr": "min($value, 4096)"},
///   {
///     "kind": "when",
///     "cond": {
///         "eq": ["$ctx.provider", "deepseek"]
///     },
///     "then": [
///       {
///         "kind": "map_value",
///         "path": "reasoning_effort",
///         "mappings": {
///           "medium": { "thinking": { "type": "enabled" } },
///           "high": { "thinking": { "type": "enabled" } }
///         },
///         "default": { "thinking": { "type": "disabled" } },
///         "remove_source": true
///       }
///     ],
///     "else": [{ "kind": "remove", "path": "reasoning_effort" }]
///   },
///   {
///     "kind": "for_each",
///     "path": "messages",
///     "then": [
///       { "kind": "when", "cond": { "eq": ["$value.role", "assistant"] },
///         "then": [{ "kind": "remove", "path": "reasoning_content" }] }
///     ]
///   }
///   {
///     "__tips": "don't need 'path' if the value is an array object self",
///     "kind": "for_each",
///     "then": [
///       { "kind": "when", "cond": { "eq": ["$value.role", "assistant"] },
///         "then": [{ "kind": "remove", "path": "reasoning_content" }] }
///     ]
///   }
/// ]
///  ```
#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RawOp {
    Set {
        path: String,
        value: Value,
    },
    Remove {
        path: String,
    },
    MapValue {
        path: String,
        mappings: Value,
        #[serde(default)]
        default: Option<Value>,
        #[serde(default)]
        remove_source: bool,
    },
    Compute {
        path: String,
        expr: String,
    },
    ForEach {
        #[serde(default = "root_path")]
        path: String,
        then: Vec<RawOp>,
    },
    When {
        cond: Value,
        then: Vec<RawOp>,
        #[serde(rename = "else", default)]
        else_: Option<Vec<RawOp>>,
    },
}

fn root_path() -> String {
    path::ROOT_PATH.to_string()
}

#[derive(Debug, Clone)]
enum CompiledOp {
    Set {
        segs: Vec<String>,
        value: Value,
    },
    Remove {
        segs: Vec<String>,
    },
    MapValue {
        segs: Vec<String>,
        mappings: Vec<(Value, Value)>,
        default: Option<Value>,
        remove_source: bool,
    },
    Compute {
        segs: Vec<String>,
        op_tree: evalexpr::Node,
    },
    ForEach {
        segs: Vec<String>,
        then: Vec<CompiledOp>,
    },
    When {
        cond: CompiledCond,
        then: Vec<CompiledOp>,
        else_: Vec<CompiledOp>,
    },
}

impl CompiledOp {
    fn exec(&self, body: &mut Value, ctx: &super::EvalContext) -> Result<()> {
        match self {
            CompiledOp::Set { segs, value } => {
                let dst = path::walk(body, segs)?;
                *dst = value.clone();
                Ok(())
            }
            CompiledOp::Remove { segs } => path::remove(body, segs),
            CompiledOp::MapValue {
                segs,
                mappings,
                default,
                remove_source,
            } => {
                let source_val = path::get(body, segs)?;
                let target = find_mapping(mappings, source_val, default.as_ref());
                if *remove_source {
                    log::debug!("[MapValue] remove source");
                    let _ = path::remove(body, segs);
                }
                if let Some(target) = target {
                    if let Value::Object(map) = target
                        && let Value::Object(body) = body
                    {
                        merge_root(body, map);
                        Ok(())
                    } else {
                        Err(Error::Path(
                            "target value or body is not an object".to_string(),
                        ))
                    }
                } else {
                    log::warn!("[MapValue] no target value found");
                    Ok(())
                }
            }
            CompiledOp::Compute { segs, op_tree } => {
                let current = path::get(body, segs)?;
                let result = eval_compute(op_tree, current, ctx)?;
                let dst = path::walk(body, segs)?;
                *dst = result;
                Ok(())
            }
            CompiledOp::ForEach { segs, then } => {
                let items = match path::get_mut(body, segs)? {
                    None => return Ok(()),
                    Some(Value::Array(items)) => items,
                    Some(_) => {
                        let path = if segs.is_empty() {
                            path::ROOT_PATH
                        } else {
                            &segs.join(".")
                        };
                        return Err(Error::Path(format!("{path} is not an array")));
                    }
                };
                for item in items.iter_mut().filter(|item| item.is_object()) {
                    for op in then {
                        op.exec(item, ctx)?;
                    }
                }
                Ok(())
            }
            CompiledOp::When { cond, then, else_ } => {
                if cond.eval(body, ctx)? {
                    for op in then {
                        op.exec(body, ctx)?;
                    }
                    Ok(())
                } else {
                    for op in else_ {
                        op.exec(body, ctx)?;
                    }
                    Ok(())
                }
            }
        }
    }
}

fn compile_op(raw: RawOp, out: &mut Vec<CompiledOp>) -> Result<()> {
    match raw {
        RawOp::Set { path, value } => {
            let segs = path::segments(&path);
            out.push(CompiledOp::Set { segs, value });
        }
        RawOp::Remove { path } => {
            let segs = path::segments(&path);
            out.push(CompiledOp::Remove { segs });
        }
        RawOp::MapValue {
            path,
            mappings,
            default,
            remove_source,
        } => {
            let segs = path::segments(&path);
            let mappings = compile_mappings(&mappings)?;
            if default.as_ref().is_some_and(|target| !target.is_object()) {
                return Err(Error::InvalidRule(
                    "map_value default must be an object".into(),
                ));
            }
            out.push(CompiledOp::MapValue {
                segs,
                mappings,
                default,
                remove_source,
            });
        }
        RawOp::Compute { path, expr } => {
            let segs = path::segments(&path);
            let op_tree = evalexpr::build_operator_tree(&expr)?;
            out.push(CompiledOp::Compute { segs, op_tree });
        }
        RawOp::ForEach {
            path: raw_path,
            then,
        } => {
            let segs = path::segments(&raw_path);
            let mut ops = Vec::new();
            for op in then {
                compile_op(op, &mut ops)?;
            }
            out.push(CompiledOp::ForEach { segs, then: ops });
        }
        RawOp::When { cond, then, else_ } => {
            let cond = CompiledCond::compile(&cond)?;
            let mut then_ops = Vec::new();
            for t in then {
                compile_op(t, &mut then_ops)?;
            }
            let mut else_ops = Vec::new();
            if let Some(el) = else_ {
                for e in el {
                    compile_op(e, &mut else_ops)?;
                }
            }
            out.push(CompiledOp::When {
                cond,
                then: then_ops,
                else_: else_ops,
            });
        }
    }
    Ok(())
}

fn compile_mappings(raw: &Value) -> Result<Vec<(Value, Value)>> {
    let obj = raw.as_object().ok_or_else(|| {
        Error::InvalidRule("mappings must be an object of source_value -> target_value".into())
    })?;
    let mut result = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        if !v.is_object() {
            return Err(Error::InvalidRule(
                "map_value targets must be objects".into(),
            ));
        }
        let key = if k == "null" {
            Value::Null
        } else {
            serde_json::from_str(k).unwrap_or_else(|_| Value::String(k.clone()))
        };
        result.push((key, v.clone()));
    }
    Ok(result)
}

fn find_mapping<'a>(
    mappings: &'a [(Value, Value)],
    source: Option<&Value>,
    default: Option<&'a Value>,
) -> Option<&'a Value> {
    match source {
        Some(source) => mappings
            .iter()
            .find(|(key, _)| key == source)
            .map(|(_, target)| target)
            .or(default),
        None => default,
    }
}

fn eval_compute(op_tree: &Node, current_value: Option<&Value>, ctx: &EvalContext) -> Result<Value> {
    let mut eval_ctx = HashMapContext::new();
    let _ = eval_ctx.set_value("$value".to_string(), json_to_evalexpr(current_value));
    // TODO: Support nested `$ctx` paths in expressions
    for (k, v) in ctx.entries() {
        let _ = eval_ctx.set_value(format!("$ctx.{k}"), json_to_evalexpr(Some(v)));
    }
    let result = op_tree.eval_with_context_mut(&mut eval_ctx)?;
    Ok(evalexpr_to_json(result))
}

fn json_to_evalexpr(v: Option<&Value>) -> evalexpr::Value {
    if let Some(v) = v {
        match v {
            Value::Bool(b) => evalexpr::Value::Boolean(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    evalexpr::Value::Int(i)
                } else if let Some(f) = n.as_f64() {
                    evalexpr::Value::Float(f)
                } else {
                    evalexpr::Value::Empty
                }
            }
            Value::String(s) => evalexpr::Value::String(s.clone()),
            Value::Array(arr) => {
                let items: Vec<evalexpr::Value> =
                    arr.iter().map(|v| json_to_evalexpr(Some(v))).collect();
                evalexpr::Value::Tuple(items)
            }
            Value::Object(_) | Value::Null => evalexpr::Value::Empty,
        }
    } else {
        evalexpr::Value::Empty
    }
}

fn evalexpr_to_json(v: evalexpr::Value) -> Value {
    match v {
        evalexpr::Value::Int(i) => Value::Number(i.into()),
        evalexpr::Value::Float(f) => {
            let n = serde_json::Number::from_f64(f).unwrap_or_else(|| 0.into());
            Value::Number(n)
        }
        evalexpr::Value::String(s) => Value::String(s),
        evalexpr::Value::Boolean(b) => Value::Bool(b),
        evalexpr::Value::Empty => Value::Null,
        evalexpr::Value::Tuple(items) => {
            Value::Array(items.into_iter().map(evalexpr_to_json).collect())
        }
    }
}

/// TODO: Decide whether merges should preserve existing request fields
fn merge_root(body: &mut serde_json::Map<String, Value>, map: &serde_json::Map<String, Value>) {
    for (k, v) in map {
        match (body.get_mut(k), v) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                for (ik, iv) in incoming {
                    existing.insert(ik.clone(), iv.clone());
                }
            }
            (_, incoming) => {
                body.insert(k.clone(), incoming.clone());
            }
        }
    }
}
