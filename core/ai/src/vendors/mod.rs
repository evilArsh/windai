use super::error::AdapterError;
use serde::Serialize;
use serde_json::{Map, Value};

pub mod deepseek_ocr;
pub mod openai_completion;
pub mod openai_responses;

pub(crate) mod schema;

pub(crate) fn with_config(
    request: &impl Serialize,
    config: Option<&Map<String, Value>>,
) -> Result<Value, AdapterError> {
    let mut body = serde_json::to_value(request)?;
    if let (Some(body), Some(config)) = (body.as_object_mut(), config) {
        for (key, value) in config {
            match (body.get_mut(key), value) {
                (Some(Value::Object(merged)), Value::Object(extra)) => merged.extend(extra.clone()),
                (Some(Value::Array(merged)), Value::Array(extra)) => {
                    merged.extend(extra.iter().cloned())
                }
                (Some(slot), value) => *slot = value.clone(),
                (None, value) => {
                    body.insert(key.clone(), value.clone());
                }
            }
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::with_config;
    use serde_json::{Value, json};

    /// 用一份请求和一份 config 构造 body，两份都按同一批字段声明
    fn body_of(config: Value) -> Value {
        let request = json!({
            "temperature": 0.2,
            "stop": ["\n\n"],
            "reasoning": { "effort": "low", "summary": "auto" },
            "thinking": { "budget": { "tokens": 8 } },
            "stream": true
        });
        let config = config.as_object().cloned().expect("object config");
        with_config(&request, Some(&config)).expect("build the body")
    }

    #[test]
    fn a_config_scalar_overrides_the_request_field() {
        let body = body_of(json!({ "temperature": 0.9, "stream": false }));
        assert_eq!(body["temperature"], json!(0.9));
        assert_eq!(body["stream"], json!(false));
    }

    #[test]
    fn a_config_object_merges_one_level_into_the_request_object() {
        let body = body_of(json!({ "reasoning": { "effort": "high" } }));
        assert_eq!(
            body["reasoning"],
            json!({ "effort": "high", "summary": "auto" })
        );
    }

    #[test]
    fn a_config_object_replaces_a_nested_request_object_as_a_whole() {
        let body = body_of(json!({ "thinking": { "budget": { "tokens": 16 } } }));
        assert_eq!(body["thinking"], json!({ "budget": { "tokens": 16 } }));
    }

    #[test]
    fn a_config_array_appends_to_the_request_array() {
        let body = body_of(json!({ "stop": ["END"] }));
        assert_eq!(body["stop"], json!(["\n\n", "END"]));
    }

    #[test]
    fn a_config_value_of_another_type_and_a_missing_key_both_replace() {
        let body = body_of(json!({ "stop": "END", "reasoning_effort": "high" }));
        assert_eq!(body["stop"], json!("END"));
        assert_eq!(body["reasoning_effort"], json!("high"));
    }

    #[test]
    fn a_config_null_overrides_the_request_field() {
        let body = body_of(json!({ "temperature": null }));
        assert!(body["temperature"].is_null());
    }
}
