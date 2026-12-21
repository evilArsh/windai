use super::{
    EvalContext,
    cond::{CompiledCond, Condition},
    error::{Error, Result},
    path,
};
use evalexpr::{self, ContextWithMutableVariables, HashMapContext, Node};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct RuleSet {
    ops: Vec<CompiledOp>,
}

impl RuleSet {
    pub fn new() -> Self {
        Self { ops: vec![] }
    }
    pub fn from_json(json: &str) -> Result<Self> {
        let rule: Rule =
            serde_json::from_str(json).map_err(|e| Error::InvalidRule(e.to_string()))?;
        rule.compile()
    }
    pub fn append_rule_str(&mut self, json: &str) -> Result<()> {
        self.ops.extend(Self::from_json(json)?.ops);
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

/// Rewrite a JSON value using dot-separated object keys. The path $ selects the current root
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum Rule {
    /// Apply a single operation directly
    One(Operation),
    /// Run operations in order, each using the result of the previous one
    Many(Vec<Operation>),
    /// Object form of an ordered sequence
    Wrapped {
        /// Operations to apply in order. An empty list leaves the input unchanged
        rules: Vec<Operation>,
    },
}

impl Rule {
    pub fn operations(&self) -> &[Operation] {
        match self {
            Self::One(op) => std::slice::from_ref(op),
            Self::Many(ops) | Self::Wrapped { rules: ops } => ops,
        }
    }

    pub fn compile(&self) -> Result<RuleSet> {
        let mut ops = Vec::new();
        for operation in self.operations() {
            compile_op(operation.clone(), &mut ops)?;
        }
        Ok(RuleSet { ops })
    }
}

/// The kind tag selects how to transform the current JSON value
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    /// Assign a value, creating missing intermediate objects
    Set {
        /// Destination key path or $ to replace the entire current value
        path: String,
        /// Literal JSON to store. Strings beginning with $ are preserved
        value: Value,
    },
    /// Delete a field if present
    Remove {
        /// Key path under an existing object. Removing $ is invalid
        path: String,
    },
    /// Select fields to merge into the current root object
    MapValue {
        /// Source key path to look up before merging
        path: String,
        /// Map source values to objects. Keys are parsed as JSON when possible, otherwise as strings
        mappings: BTreeMap<String, serde_json::Map<String, Value>>,
        /// Object to merge if the source field is absent or unmatched. Omit to skip the merge
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<serde_json::Map<String, Value>>,
        /// Delete the source field before merging, even without a match. Defaults to false
        #[serde(default)]
        remove_source: bool,
    },
    /// Replace a value with the result of an expression
    Compute {
        /// Read the old value here and write the result to the same path
        path: String,
        /// An evalexpr expression using $value for the old value and $ctx.key for top-level context entries
        expr: String,
    },
    /// Transform object elements of an array, skipping other elements
    ForEach {
        /// Array path. Omit to iterate over the current root array
        #[serde(default = "root_path")]
        path: String,
        /// Operations to run with each object as the current root
        then: Vec<Operation>,
    },
    /// Choose one sequence of operations based on a condition
    When {
        /// Test the current value after all preceding operations
        cond: Condition,
        /// Operations to run when the test succeeds
        then: Vec<Operation>,
        /// Operations to run when the test fails. Omit to leave the value unchanged
        #[serde(rename = "else", default, skip_serializing_if = "Option::is_none")]
        else_: Option<Vec<Operation>>,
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

fn compile_op(raw: Operation, out: &mut Vec<CompiledOp>) -> Result<()> {
    match raw {
        Operation::Set { path, value } => {
            let segs = path::segments(&path);
            out.push(CompiledOp::Set { segs, value });
        }
        Operation::Remove { path } => {
            let segs = path::segments(&path);
            out.push(CompiledOp::Remove { segs });
        }
        Operation::MapValue {
            path,
            mappings,
            default,
            remove_source,
        } => {
            let segs = path::segments(&path);
            let mappings = mappings
                .into_iter()
                .map(|(key, value)| {
                    let source = serde_json::from_str(&key).unwrap_or(Value::String(key));
                    (source, Value::Object(value))
                })
                .collect();
            let default = default.map(Value::Object);
            out.push(CompiledOp::MapValue {
                segs,
                mappings,
                default,
                remove_source,
            });
        }
        Operation::Compute { path, expr } => {
            let segs = path::segments(&path);
            let op_tree = evalexpr::build_operator_tree(&expr)?;
            out.push(CompiledOp::Compute { segs, op_tree });
        }
        Operation::ForEach {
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
        Operation::When { cond, then, else_ } => {
            let cond = cond.into();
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
