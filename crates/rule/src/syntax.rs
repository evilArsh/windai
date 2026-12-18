use super::compile::RawOp;
use schemars::schema_for;
use serde_json::{Value, json};

pub fn syntax() -> Value {
    json!({
        "format":"Model rule accepts one operation, an ordered array of operations or an object holding the array under rules. Each operation sees previous changes. Pass rule: null to write_rule to clear the rule.",
        "schema":schema_for!(Vec<RawOp>),
        "paths":"Dot-separated object keys. $ by itself denotes the current root. An empty path denotes an empty key. Use for_each to traverse arrays. Missing intermediate keys are created only when writing.",
        "operations":{
            "set":"Assign a literal JSON value at path. Set $ to replace the current root.",
            "remove":"Delete the field at path. A missing leaf is ignored. Removing $ is invalid.",
            "map_value":"Read path. Mapping keys are parsed as JSON if possible, otherwise as strings. The matched object or optional default object is merged into the current root. Object fields merge one level. remove_source defaults to false and removes the input even on a miss when true.",
            "compute":"Evaluate expr using evalexpr and assign the result at path. $value is the old field value. $ctx.field reads a top-level model property. Arrays become tuples, missing values, objects and null become empty. Supported expressions include arithmetic, comparisons, boolean operators and functions such as min and max.",
            "when":"Evaluate cond. Execute then on success, otherwise execute the optional else list.",
            "for_each":"Apply then to each object element of the array at path. Defaults to $. Ignore missing leaves and non-object elements. A non-array target fails."
        },
        "conditions":{
            "format":"Use one condition operator per object. eq and neq compare exactly two operands. exists tests a path on the current root, including a null leaf. and and or take arrays of conditions. not takes one condition.",
            "operands":"Literal JSON or a string variable. $value is the current root, $value.key is a field and $ctx.key is a model field. Nested paths are supported. Unresolved variables evaluate to null.",
            "context":["source","provider","name","description","adapter","base_url","endpoint","context_window","config","rule_str"],
            "eq":["$value.model","example"],
            "neq":["$ctx.adapter","deepseek_ocr"],
            "exists":"messages",
            "not":{"exists":"stream"},
            "and":[{"exists":"model"},{"neq":["$value.model",null]}],
            "or":[{"eq":["$value.model","one"]},{"eq":["$value.model","two"]}]
        },
        "example":{
            "body":{"messages":[{"role":"assistant","temporary":true}],"level":"high"},
            "rule":[
                {"kind":"set","path":"max_tokens","value":8192},
                {"kind":"compute","path":"max_tokens","expr":"min($value, 4096)"},
                {"kind":"map_value","path":"level","mappings":{"high":{"thinking":{"type":"enabled"}}},"default":{"thinking":{"type":"disabled"}},"remove_source":true},
                {"kind":"for_each","path":"messages","then":[
                    {"kind":"when","cond":{"and":[{"exists":"temporary"},{"eq":["$value.role","assistant"]}]},
                     "then":[{"kind":"remove","path":"temporary"}],"else":[]}
                ]}
            ]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::syntax;
    use crate::{EvalContext, RuleSet};
    use serde_json::json;

    #[test]
    fn documented_operations_and_conditions_compile_and_run() {
        let spec = syntax();
        let example = &spec["example"];
        let mut body = example["body"].clone();
        RuleSet::from_json(&example["rule"].to_string())
            .unwrap()
            .apply(&mut body, &EvalContext::new())
            .unwrap();
        assert_eq!(
            body,
            json!({"max_tokens":4096,"thinking":{"type":"enabled"},"messages":[{"role":"assistant"}]})
        );
        for name in ["eq", "neq", "exists", "not", "and", "or"] {
            let rule = json!([{"kind":"when","cond":{(name):spec["conditions"][name]},"then":[]}]);
            RuleSet::from_json(&rule.to_string())
                .unwrap()
                .apply(&mut body, &EvalContext::new())
                .unwrap();
        }
    }

    #[test]
    fn invalid_fields_and_mapping_targets_fail_during_compilation() {
        for operation in [
            json!({"kind":"remove","path":"x","extra":true}),
            json!({"kind":"map_value","path":"x","mappings":{"a":1}}),
            json!({"kind":"map_value","path":"x","mappings":{},"default":"wrong"}),
        ] {
            assert!(RuleSet::from_json(&json!([operation]).to_string()).is_err());
        }
    }
}
