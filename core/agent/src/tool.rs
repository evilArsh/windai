use super::error::{CoreError, Result};
use async_trait::async_trait;
use schemars::{Schema, schema_for};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use wind_ai::{Content, Message, Role};

pub mod plan;

const NAME_MAX: usize = 64;

/// builtin 工具
#[async_trait]
pub trait BuiltinCaller: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters(&self) -> Option<Value>;
    async fn call(&self, arguments: Value) -> Result<Value>;

    /// 是否允许智能选择运行模式
    fn mode(&self) -> bool {
        true
    }

    /// 是否允许 fork 父 Agent 上下文
    fn fork(&self) -> bool {
        false
    }
}

/// mcp 工具
#[async_trait]
pub trait McpCaller: Send + Sync {
    /// 返回值成为工具结果内容
    async fn call(&self, name: &str, arguments: Value) -> Result<Value>;

    async fn list_tools(&self) -> Result<Vec<Spec>>;

    /// 是否允许智能选择运行模式
    fn mode(&self) -> bool {
        true
    }

    /// 是否允许 fork 父 Agent 上下文
    fn fork(&self) -> bool {
        false
    }
}

#[async_trait]
pub trait ModRuntime: Send + Sync {
    async fn call(&self, module: &str, function: &str, arguments: Value) -> Result<Value>;
}

/// Arguments of one tool call
#[derive(Debug, Default, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolArg {
    /// Wait for the result (sync) or keep going and read the result later (background).
    #[serde(
        default,
        deserialize_with = "provided",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Mode")]
    pub mode: Option<Mode>,
    pub params: Value,
    /// Run the task on its own copy of the current conversation.
    #[serde(
        default,
        deserialize_with = "provided",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub fork: Option<bool>,
    /// Set to true when this call needs human approval before execution; omit otherwise.
    #[serde(
        default,
        deserialize_with = "provided",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub approval: Option<bool>,
}

fn provided<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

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
    schemars::JsonSchema,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Execute the tool call synchronously.
    #[default]
    Sync,
    /// Execute the tool call in the background (non-blocking).
    Background,
}

impl Mode {
    pub fn is_sync(&self) -> bool {
        matches!(self, Mode::Sync)
    }
    pub fn is_background(&self) -> bool {
        matches!(self, Mode::Background)
    }
}

pub(crate) fn arguments_schema(mut input: Value, mode: bool, fork: bool, approval: bool) -> Schema {
    let mut schema = schema_for!(ToolArg);
    if let Some(properties) = schema
        .pointer_mut("/properties")
        .and_then(Value::as_object_mut)
    {
        if let Some(object) = input.as_object_mut() {
            object
                .entry("$id")
                .or_insert_with(|| json!("urn:windai:tool-input"));
        }
        properties.insert("params".to_owned(), input);
        if !mode {
            properties.remove("mode");
        }
        if !fork {
            properties.remove("fork");
        }
        if !approval {
            properties.remove("approval");
        }
    }
    schema.insert("required".to_string(), json!(["params"]));
    schema
}

#[derive(Debug, Clone)]
pub struct Spec {
    pub name: String,
    pub description: String,
    pub parameters: Option<Schema>,
}

pub(crate) fn parse_arguments(arguments: Option<&str>) -> Result<ToolArg> {
    let arguments = arguments.ok_or_else(|| CoreError::Denied("missing tool arguments".into()))?;
    if !arguments.trim_start().starts_with('{') {
        return Err(CoreError::Denied("tool arguments must be an object".into()));
    }
    serde_json::from_str(arguments)
        .map_err(|error| CoreError::Denied(format!("invalid tool arguments: {error}")))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub(crate) fn check_name(name: &str) -> Result<()> {
    if !valid_name(name) {
        return Err(CoreError::Denied(format!("invalid tool name: {name}")));
    }
    Ok(())
}

pub(crate) fn stored_request(input: &[Message]) -> Option<(&str, &str, Option<&str>)> {
    let [
        Message {
            role: Role::User,
            content,
            ..
        },
    ] = input
    else {
        return None;
    };
    let [
        Content::ToolCallReq {
            call_id,
            call_name,
            call_arguments,
        },
    ] = content.as_slice()
    else {
        return None;
    };
    Some((call_id, call_name, call_arguments.as_deref()))
}


/// wind_agent::tool::plan::decide 
/// 
/// ```text
/// input:  Message{Assistant,[ToolCallReq,ToolCallReq]} 
/// output: [Message{User,[ToolCallReq]}, Message{User,[ToolCallReq]}]
/// ```
pub(crate) fn stored_call(input: &[Message]) -> Result<(String, String, Value)> {
    let (call_id, call_name, arguments) = stored_request(input)
        .ok_or_else(|| CoreError::Denied("expected a single stored tool request".into()))?;
    if call_id.trim().is_empty() {
        return Err(CoreError::Denied("missing stored tool call ID".into()));
    }
    check_name(call_name)?;
    let arguments =
        arguments.ok_or_else(|| CoreError::Denied("missing stored tool arguments".into()))?;
    let params = serde_json::from_str(arguments)
        .map_err(|error| CoreError::Denied(format!("invalid stored tool arguments: {error}")))?;
    Ok((call_id.to_owned(), call_name.to_owned(), params))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wind_ai::{Content, Message, Role};

    #[test]
    fn envelope_requires_params_and_rejects_null_controls() {
        let null = parse_arguments(Some(r#"{"params":null}"#)).unwrap();
        assert_eq!(null.params, json!(null));
        for invalid in [
            "{}",
            "[null, null, null]",
            r#"{"params":42,"mode":null}"#,
            r#"{"fork":null,"params":42}"#,
            r#"{"params":42,"other":true}"#,
        ] {
            assert!(parse_arguments(Some(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn stored_call_requires_one_call_with_json_and_never_unwraps_params() {
        let message = |params: Option<&str>| {
            Message::new(
                Role::User,
                vec![Content::ToolCallReq {
                    call_id: "id".into(),
                    call_name: "echo".into(),
                    call_arguments: params.map(str::to_owned),
                }],
            )
        };
        let nested = message(Some(r#"{"params":false}"#));
        assert_eq!(
            stored_call(std::slice::from_ref(&nested)).unwrap(),
            ("id".into(), "echo".into(), json!({"params":false}))
        );
        assert_eq!(
            stored_call(&[message(Some("null"))]).unwrap().2,
            Value::Null
        );
        assert!(stored_call(&[nested.clone(), nested]).is_err());
        assert!(stored_call(&[message(None)]).is_err());
        assert!(stored_call(&[]).is_err());
    }

    #[test]
    fn stored_call_requires_exactly_one_user_request_with_an_id_and_name() {
        let block = |id: &str, name: &str| Content::ToolCallReq {
            call_id: id.into(),
            call_name: name.into(),
            call_arguments: Some("null".into()),
        };
        for input in [
            vec![Message::new(Role::Assistant, vec![block("id", "read")])],
            vec![Message::new(
                Role::User,
                vec![block("id", "read"), Content::new_text("more")],
            )],
            vec![
                Message::new(Role::User, vec![block("id", "read")]),
                Message::new(
                    Role::Tool,
                    vec![Content::new_tool_result("id", Value::Null)],
                ),
            ],
            vec![Message::new(Role::User, vec![block("", "read")])],
            vec![Message::new(Role::User, vec![block("id", "")])],
        ] {
            assert!(stored_call(&input).is_err(), "{input:?}");
        }
    }
}
