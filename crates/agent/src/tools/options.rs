use crate::error::CoreError;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::de::{self, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Deserializer, Value};
use std::fmt;
use std::marker::PhantomData;
use std::sync::LazyLock;
use strum::IntoEnumIterator;
use tools::{Capability, ToolCapabilities};

/// How the tool call runs
#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Default,
    strum::AsRefStr,
    strum::EnumString,
    strum::Display,
    JsonSchema,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Wait for the result
    #[default]
    Sync,
    /// Return immediately while the task runs
    Background,
}

impl Mode {
    pub fn is_background(&self) -> bool {
        matches!(self, Mode::Background)
    }
}

/// Execution options for this call
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CallOptions {
    /// When to return control to the caller
    pub mode: Mode,
    /// Inherit completed conversation rounds before the current user request
    pub fork: bool,
    /// Request human approval before starting the call
    pub approval: bool,
}

impl CallOptions {
    pub(super) fn schema(capabilities: ToolCapabilities) -> Value {
        static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
            SchemaSettings::default()
                .with(|settings| settings.inline_subschemas = true)
                .into_generator()
                .into_root_schema_for::<CallOptions>()
                .to_value()
        });
        let mut schema = SCHEMA.clone();
        if let Some(properties) = schema["properties"].as_object_mut() {
            properties.retain(|name, _| {
                Capability::iter().any(|cap| cap.as_ref() == name && capabilities.contains(cap))
            });
        }
        schema
    }

    pub(crate) fn validate(&self, capabilities: ToolCapabilities) -> Result<(), CoreError> {
        for cap in Capability::iter() {
            let enabled = match cap {
                Capability::Mode => self.mode != Mode::default(),
                Capability::Fork => self.fork,
                Capability::Approval => self.approval,
            };
            if enabled && !capabilities.contains(cap) {
                return Err(CoreError::Denied(format!(
                    "unsupported option: {}",
                    cap.as_ref()
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolArg {
    pub params: Value,
    #[serde(default, deserialize_with = "object")]
    pub options: CallOptions,
}

impl ToolArg {
    pub(crate) fn parse(arguments: &str) -> serde_json::Result<Self> {
        let mut deserializer = Deserializer::from_str(arguments);
        let arg = object(&mut deserializer)?;
        deserializer.end()?;
        Ok(arg)
    }
}

// Tool calls require named fields even where Serde accepts positional arrays
fn object<'de, T: Deserialize<'de>, D: de::Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    struct Object<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(Object(PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;
    use schemars::schema_for;
    use serde_json::json;

    #[test]
    fn mode_display_matches_option_values() {
        for (mode, value) in [(Mode::Sync, "sync"), (Mode::Background, "background")] {
            assert_eq!(mode.to_string(), value);
            assert_eq!(mode.as_ref(), value);
            assert_eq!(value.parse::<Mode>().unwrap(), mode);
            assert_eq!(json!(mode), value);
        }
    }

    #[test]
    fn schema_keys_match_capabilities_and_allow_omission() {
        let all = Capability::iter().fold(ToolCapabilities::NONE, ToolCapabilities::with);
        let schema = CallOptions::schema(all);
        let fields = schema["properties"].as_object().expect("properties");
        assert_eq!(fields.len(), Capability::iter().count());
        let full = schema_for!(CallOptions).to_value();
        assert_eq!(
            full["properties"].as_object().expect("all fields").len(),
            fields.len()
        );
        for cap in Capability::iter() {
            assert!(fields.contains_key(cap.as_ref()));
            let filtered = CallOptions::schema(all.without(cap));
            assert!(filtered["properties"].get(cap.as_ref()).is_none());
        }
        let validator = jsonschema::validator_for(&schema).expect("options schema");
        assert!(validator.is_valid(&json!({})));
        assert!(validator.is_valid(&json!({"mode":"background","fork":true,"approval":true})));
        assert!(!validator.is_valid(&json!({"extra":true})));
    }
}
