use super::{Mode, parse_arguments};
use crate::error::{CoreError, Result};
use crate::router::Router;
use serde_json::Value;
use wind_ai::{Content, Message};

#[derive(Clone, Debug, Default)]
pub struct ToolPlan {
    pub calls: Vec<CallDecision>,
}

#[derive(Clone, Debug)]
pub enum CallDecision {
    Allow(PlannedCall),
    Suspend(PlannedCall),
    Deny { call_id: String, reason: String },
}

impl CallDecision {
    pub(crate) fn call_id(&self) -> &str {
        match self {
            Self::Allow(call) | Self::Suspend(call) => &call.call_id,
            Self::Deny { call_id, .. } => call_id,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlannedCall {
    pub call_id: String,
    pub call_name: String,
    pub input: Vec<Content>,
    pub mode: Mode,
    pub fork: bool,
}

pub fn build_plan(router: &Router, message: &Message) -> ToolPlan {
    let mut plan = ToolPlan::default();
    for content in &message.content {
        if let Content::ToolCallReq {
            call_id,
            call_name,
            call_arguments,
        } = content
        {
            let decision = decide(router, call_id, call_name, call_arguments.as_deref())
                .unwrap_or_else(|error| CallDecision::Deny {
                    call_id: call_id.clone(),
                    reason: error.to_string(),
                });
            plan.calls.push(decision);
        }
    }
    plan
}

fn decide(
    router: &Router,
    call_id: &str,
    name: &str,
    arguments: Option<&str>,
) -> Result<CallDecision> {
    if call_id.trim().is_empty() {
        return Err(CoreError::Denied("missing tool call ID".into()));
    }
    let route = router
        .get(name)
        .filter(|route| route.visible)
        .ok_or_else(|| CoreError::Denied(format!("unknown tool: {name}")))?;
    let args = parse_arguments(arguments)?;
    if args.mode.is_some() && !route.mode {
        return Err(CoreError::Denied(format!("{name} does not accept mode")));
    }
    if args.fork.is_some() && !route.fork {
        return Err(CoreError::Denied(format!("{name} does not accept fork")));
    }
    let approval = args.approval.unwrap_or_default();
    if approval && !route.approval {
        return Err(CoreError::Denied(format!(
            "{name} does not accept approval"
        )));
    }
    let mode = args.mode.unwrap_or_default();
    let input = if route.is_capability() {
        capability_input(args.params)?
    } else {
        route.validate_params(&args.params)?;
        vec![Content::new_tool_req(
            call_id,
            name,
            Some(args.params.to_string()),
        )]
    };
    let call = PlannedCall {
        call_id: call_id.into(),
        call_name: name.into(),
        input,
        mode,
        fork: args.fork.unwrap_or_default(),
    };
    Ok(if approval {
        CallDecision::Suspend(call)
    } else {
        CallDecision::Allow(call)
    })
}

fn capability_input(params: Value) -> Result<Vec<Content>> {
    let contents: Vec<Content> = serde_json::from_value(params)
        .map_err(|error| CoreError::Denied(format!("invalid route params: {error}")))?;
    if contents.is_empty() {
        return Err(CoreError::Denied("route params cannot be empty".into()));
    }
    let mut input = Vec::new();
    let mut texts = Vec::new();
    let mut text_index = None;
    for content in contents {
        match content {
            Content::Audio { .. } | Content::File { .. } | Content::Image { .. } => {
                input.push(content)
            }
            other => {
                text_index.get_or_insert(input.len());
                texts.push(other.to_string());
            }
        }
    }
    if let Some(index) = text_index {
        input.insert(index, Content::new_text(texts.join("\n\n")));
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::{Route, RouteSource};
    use crate::tools::{ModRuntime, Spec};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use wind_ai::{AdapterType, Model, Role};

    struct NoMod;

    #[async_trait::async_trait]
    impl ModRuntime for NoMod {
        async fn call(&self, _: &str, _: &str, _: Value) -> Result<Value> {
            unreachable!("the route must not execute")
        }
    }

    fn router() -> Router {
        let mut router = Router::new("chat");
        let mut chat = Route::capability(
            "chat",
            "chat capability",
            Model::new(
                "chat",
                AdapterType::OpenAICompletion,
                "http://localhost",
                "",
            ),
        );
        chat.mode = true;
        chat.fork = true;
        router.replace(RouteSource::Host, vec![chat]).unwrap();
        let schema = json!({"type": ["object", "null"], "properties": {"params": {"type": "string"}}, "required": ["params"]});
        let route = |name: &str| {
            Route::module(
                Spec {
                    name: name.into(),
                    description: String::new(),
                    parameters: Some(schema.clone().try_into().unwrap()),
                },
                "module",
                name,
                Arc::new(NoMod),
            )
        };
        let mut read = route("read");
        read.mode = true;
        read.fork = false;
        read.approval = true;
        let mut hidden = route("hidden");
        hidden.visible = false;
        let mut plain = route("plain");
        plain.mode = false;
        router
            .replace(RouteSource::Mod("module".into()), vec![read, hidden, plain])
            .unwrap();
        router
    }

    fn request(id: &str, name: &str, arguments: Option<&str>) -> Content {
        Content::ToolCallReq {
            call_id: id.into(),
            call_name: name.into(),
            call_arguments: arguments.map(str::to_owned),
        }
    }

    #[test]
    fn mixed_calls_keep_order_and_preserve_business_params_and_null() {
        let message = Message::new(
            Role::Assistant,
            vec![
                Content::new_text("reading"),
                request("unknown", "unregistered", Some(r#"{"params":null}"#)),
                request(
                    "read-id",
                    "read",
                    Some(r#"{"params":{"params":"a.txt"},"mode":"sync","approval":true}"#),
                ),
                request("plain-id", "plain", Some(r#"{"params":null}"#)),
            ],
        );
        let plan = build_plan(&router(), &message);
        let [
            CallDecision::Deny { call_id, .. },
            CallDecision::Suspend(read),
            CallDecision::Allow(plain),
        ] = plan.calls.as_slice()
        else {
            panic!("unexpected decisions: {plan:?}");
        };
        assert_eq!(call_id, "unknown");
        assert_eq!(
            (read.call_id.as_str(), read.call_name.as_str()),
            ("read-id", "read")
        );
        assert_eq!(read.mode, Mode::Sync);
        assert!(!read.fork);
        assert_eq!(
            read.input,
            [request("read-id", "read", Some(r#"{"params":"a.txt"}"#))]
        );
        assert_eq!(plain.input, [request("plain-id", "plain", Some("null"))]);
    }

    #[test]
    fn model_selects_approval_for_each_call_independently() {
        let message = Message::new(
            Role::Assistant,
            vec![
                request("omit", "read", Some(r#"{"params":null}"#)),
                request("off", "read", Some(r#"{"params":null,"approval":false}"#)),
                request("on", "read", Some(r#"{"params":null,"approval":true}"#)),
                request(
                    "background",
                    "read",
                    Some(r#"{"params":null,"mode":"background"}"#),
                ),
                request(
                    "disabled-off",
                    "plain",
                    Some(r#"{"params":null,"approval":false}"#),
                ),
                request(
                    "capability",
                    "chat",
                    Some(r#"{"params":[{"kind":"text","content":"go"}],"approval":true}"#),
                ),
            ],
        );
        let plan = build_plan(&router(), &message);
        let [
            CallDecision::Allow(_),
            CallDecision::Allow(_),
            CallDecision::Suspend(_),
            CallDecision::Allow(background),
            CallDecision::Allow(_),
            CallDecision::Suspend(capability),
        ] = plan.calls.as_slice()
        else {
            panic!("unexpected decisions: {plan:?}");
        };
        assert!(background.mode.is_background());
        assert_eq!(capability.call_name, "chat");
        assert_eq!(
            capability.input,
            [Content::Text {
                content: "go".into()
            }]
        );
    }

    #[test]
    fn a_background_call_can_await_approval() {
        let message = Message::new(
            Role::Assistant,
            vec![request(
                "background",
                "read",
                Some(r#"{"params":null,"mode":"background","approval":true}"#),
            )],
        );
        let plan = build_plan(&router(), &message);
        assert!(
            matches!(plan.calls.as_slice(), [CallDecision::Suspend(call)] if call.mode.is_background()),
            "{plan:?}"
        );
    }

    #[test]
    fn invalid_calls_are_denied_without_losing_their_ids() {
        let router = router();
        for (name, arguments) in [
            ("read", None),
            ("read", Some("{")),
            ("read", Some("{}")),
            ("read", Some("[]")),
            ("read", Some(r#"{"params":1}"#)),
            ("read", Some(r#"{"params":{"params":false}}"#)),
            ("read", Some(r#"{"params":null,"extra":1}"#)),
            ("read", Some(r#"{"params":null,"mode":null}"#)),
            ("read", Some(r#"{"params":null,"mode":"later"}"#)),
            ("read", Some(r#"{"params":null,"approval":null}"#)),
            ("read", Some(r#"{"params":null,"approval":"true"}"#)),
            ("read", Some(r#"{"params":null,"fork":false}"#)),
            ("plain", Some(r#"{"params":null,"mode":"sync"}"#)),
            ("hidden", Some(r#"{"params":null}"#)),
            ("chat", Some(r#"{"params":null}"#)),
            ("chat", Some(r#"{"params":[]}"#)),
            ("chat", Some(r#"{"params":[{"kind":"text"}]}"#)),
        ] {
            let message = Message::new(Role::Assistant, vec![request("invalid", name, arguments)]);
            let plan = build_plan(&router, &message);
            assert!(
                matches!(plan.calls.as_slice(), [CallDecision::Deny { call_id, reason }] if call_id == "invalid" && !reason.is_empty()),
                "{name} {arguments:?}: {plan:?}"
            );
        }
        let message = Message::new(
            Role::Assistant,
            vec![request("", "read", Some(r#"{"params":null}"#))],
        );
        assert!(
            matches!(build_plan(&router, &message).calls.as_slice(), [CallDecision::Deny { call_id, .. }] if call_id.is_empty())
        );
    }

    #[test]
    fn capability_keeps_media_and_merges_nonmedia_at_its_first_position() {
        let arguments = json!({"params": [
            {"kind":"image","content":"YWJj"},
            {"kind":"text","content":"first"},
            {"kind":"file","source":"https://example.org/example.pdf"},
            {"kind":"reasoning","content":"thinking","signature":"s"},
            {"kind":"audio","content":"AA==","format":"wav"},
            {"kind":"tool_call_req","call_id":"prior","call_name":"read","call_arguments":"{}"},
            {"kind":"tool_call_res","call_id":"prior","content":{"ok":true}},
            {"kind":"text","content":"last"}
        ], "mode":"background", "fork":true})
        .to_string();
        let message = Message::new(
            Role::Assistant,
            vec![request("delegate", "chat", Some(&arguments))],
        );
        let plan = build_plan(&router(), &message);
        let [CallDecision::Allow(call)] = plan.calls.as_slice() else {
            panic!("unexpected decision: {plan:?}")
        };
        assert_eq!(call.call_name, "chat");
        assert_eq!(call.mode, Mode::Background);
        assert!(call.fork);
        let [
            Content::Image { content },
            Content::Text { content: merged },
            Content::File { source, .. },
            Content::Audio { format, .. },
        ] = call.input.as_slice()
        else {
            panic!("unexpected input: {:?}", call.input)
        };
        assert_eq!(content, "YWJj");
        assert_eq!(
            merged,
            concat!(
                "first\n\n",
                r#"{"kind":"reasoning","content":"thinking","signature":"s"}"#,
                "\n\n",
                r#"{"kind":"tool_call_req","call_id":"prior","call_name":"read","call_arguments":"{}"}"#,
                "\n\n",
                r#"{"kind":"tool_call_res","call_id":"prior","content":{"ok":true}}"#,
                "\n\nlast"
            )
        );
        assert_eq!(source.as_deref(), Some("https://example.org/example.pdf"));
        assert_eq!(format.as_deref(), Some("wav"));
    }
}
