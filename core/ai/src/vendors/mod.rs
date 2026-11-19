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
        body.extend(
            config
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    Ok(body)
}
