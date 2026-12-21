use serde_json::Value;

pub(super) fn check_page(path: &str, content: &Value, missing: &mut Vec<String>) -> usize {
    match content {
        Value::Object(map) if map.contains_key("$schema") => {
            check(path, content, true, missing);
            1
        }
        Value::Object(map) => map
            .iter()
            .map(|(name, child)| check_page(&format!("{path}.{name}"), child, missing))
            .sum(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, child)| check_page(&format!("{path}[{index}]"), child, missing))
            .sum(),
        _ => 0,
    }
}

pub(super) fn check(path: &str, schema: &Value, required: bool, missing: &mut Vec<String>) {
    if required
        && !schema["description"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    {
        missing.push(path.to_owned());
    }
    // Schemars groups undocumented unit variants into a single enum array
    if let Some(choices) = schema.get("enum") {
        missing.push(format!("{path}.enum {choices}"));
    }
    for key in ["properties", "$defs", "patternProperties"] {
        if let Some(fields) = schema[key].as_object() {
            for (name, field) in fields {
                // Serde inserts the discriminator as a constant in the documented variant
                let tag = key == "properties" && field.get("const").is_some();
                check(&format!("{path}.{name}"), field, !tag, missing);
            }
        }
    }
    for key in ["items", "additionalProperties"] {
        if let Some(child) = schema.get(key) {
            let inline = ["properties", "oneOf", "anyOf"]
                .iter()
                .any(|k| child.get(k).is_some());
            check(&format!("{path}.{key}"), child, inline, missing);
        }
    }
    for key in ["oneOf", "anyOf", "allOf", "prefixItems"] {
        if let Some(branches) = schema[key].as_array() {
            let nullable = branches.len() == 2 && branches.iter().any(|b| b["type"] == "null");
            for (index, branch) in branches.iter().enumerate() {
                let variant =
                    matches!(key, "oneOf" | "anyOf") && !nullable && branch["type"] != "null";
                check(&format!("{path}.{key}[{index}]"), branch, variant, missing);
            }
        }
    }
}

#[test]
fn reports_missing_variant_and_payload_descriptions_inside_containers() {
    let mut input = ai::Content::input_schema().to_value();
    let variant = &mut input["items"]["oneOf"][0];
    variant["description"] = Value::Null;
    variant["properties"]["content"]["description"] = Value::from("  ");
    let mut missing = Vec::new();
    check("params", &input, false, &mut missing);
    assert_eq!(
        missing,
        ["params.items.oneOf[0]", "params.items.oneOf[0].content"]
    );
}
