use super::schema::openai_responses::{
    self, FunctionCall, FunctionCallOutput, FunctionTool, InputContent, InputItem, InputParam,
    MessageContent, OutputItem, Reasoning, Response, ResponseInputFile, ResponseInputImage,
    ResponseInputText, ResponseOutput, ResponseOutputText, ResponseRequest, ResponseStream,
    TokenUsage, Tools,
};
use super::{once, stream, with_config};
use crate::adapter::{ChatAdapter, Chunk};
use crate::error::{AdapterError, ProviderError};
use crate::eventsource::Event;
use crate::file::FileContent;
use crate::message::{Content, Delta, Message, Meta, Role, Usage};
use crate::model::Model;
use crate::tool;
use futures::Stream;
use serde_json::Value;

fn transfer_response_tools(tools: Option<&[tool::Tools]>) -> Option<Vec<Tools>> {
    tools.map(|tools| {
        tools
            .iter()
            .map(|tool| match tool {
                tool::Tools::Function(func_tool) => Tools::Function(FunctionTool {
                    r#type: String::from("function"),
                    name: func_tool.name.clone(),
                    description: func_tool.description.clone(),
                    parameters: func_tool.parameters.clone(),
                    // strict: tool.strict,
                    strict: None,
                    defer_loading: None,
                    r#async: None,
                    output_schema: None,
                    allowed_callers: None,
                }),
            })
            .collect::<Vec<Tools>>()
    })
}

fn message_item(role: Role, content: Vec<InputContent>) -> InputItem {
    InputItem::Message(openai_responses::Message {
        content: MessageContent::Parts(content),
        role,
        phase: None,
        status: None,
        r#type: Some(String::from("message")),
    })
}

fn output_text(text: &str) -> InputContent {
    InputContent::ResponseOutputText(ResponseOutputText {
        annotations: Some(Vec::new()),
        logprobs: None,
        text: text.to_owned(),
        r#type: Some(String::from("output_text")),
    })
}

fn input_text(text: &str) -> InputContent {
    InputContent::ResponseInputText(ResponseInputText {
        text: text.to_owned(),
        r#type: String::from("input_text"),
        prompt_cache_breakpoint: None,
    })
}

fn reasoning_item(signature: &Option<String>) -> Option<InputItem> {
    signature
        .as_ref()
        .and_then(|raw| serde_json::from_str::<Reasoning>(raw).ok())
        .map(InputItem::Reasoning)
}

fn assistant_items(ctx: &Message) -> Vec<InputItem> {
    let mut items = Vec::new();
    let mut texts = Vec::new();
    for content in &ctx.content {
        match content {
            Content::Text { content } => texts.push(output_text(content)),
            Content::Reasoning { signature, .. } => {
                if let Some(item) = reasoning_item(signature) {
                    if !texts.is_empty() {
                        items.push(message_item(Role::Assistant, std::mem::take(&mut texts)));
                    }
                    items.push(item);
                }
            }
            Content::ToolCall {
                call_id,
                call_name,
                call_arguments,
            } => {
                if !texts.is_empty() {
                    items.push(message_item(Role::Assistant, std::mem::take(&mut texts)));
                }
                items.push(InputItem::FunctionCall(FunctionCall {
                    arguments: call_arguments.clone(),
                    call_id: call_id.clone(),
                    name: call_name.clone(),
                    r#type: String::from("function_call"),
                    id: None,
                    namespace: None,
                    status: None,
                    caller: None,
                    r#async: None,
                }));
            }
            _ => {}
        }
    }
    if !texts.is_empty() {
        items.push(message_item(Role::Assistant, texts));
    }
    items
}

fn tool_items(ctx: &Message) -> Vec<InputItem> {
    ctx.content
        .iter()
        .filter_map(|content| match content {
            Content::ToolResult { call_id, content } => {
                Some(InputItem::FunctionCallOutput(FunctionCallOutput {
                    call_id: call_id.clone(),
                    output: Value::String(content.to_string()),
                    r#type: String::from("function_call_output"),
                    id: None,
                    status: None,
                    name: None,
                    namespace: None,
                    caller: None,
                }))
            }
            _ => {
                log::warn!(
                    "message filtered, only tool results are allowed. role: {}",
                    ctx.role
                );
                None
            }
        })
        .collect()
}

fn input_content(ctx: &Message) -> Result<Vec<InputContent>, AdapterError> {
    let mut contents = Vec::with_capacity(ctx.content.len());
    for content in &ctx.content {
        match content {
            Content::Text { content } => contents.push(input_text(content)),
            Content::Image { content } => {
                contents.push(InputContent::ResponseInputImage(ResponseInputImage {
                    detail: None,
                    r#type: String::from("input_image"),
                    file_id: None,
                    image_url: Some(content.clone()),
                    prompt_cache_breakpoint: None,
                }))
            }
            Content::File {
                content, source, ..
            } => {
                if let Some(content) = content {
                    contents.push(input_file(content, None));
                } else if let Some(source) = source {
                    let file = FileContent::read_sync(source)?;
                    contents.push(input_file(&file.data_url(), Some(&file.name)));
                }
            }
            Content::Audio {
                content, source, ..
            } => {
                if !content.is_empty() {
                    contents.push(input_file(content, None));
                } else if let Some(source) = source {
                    let file = FileContent::read_sync(source)?;
                    contents.push(input_file(&file.data_url(), Some(&file.name)));
                }
            }
            _ => {}
        }
    }
    Ok(contents)
}

fn input_file(data: &str, filename: Option<&str>) -> InputContent {
    InputContent::ResponseInputFile(ResponseInputFile {
        r#type: String::from("input_file"),
        file_data: Some(data.to_owned()),
        file_id: None,
        file_url: None,
        filename: filename.map(str::to_owned),
        detail: None,
        prompt_cache_breakpoint: None,
    })
}

pub struct OpenAIResponse;

#[async_trait::async_trait]
impl ChatAdapter for OpenAIResponse {
    fn endpoint(&self) -> &'static str {
        "/responses"
    }

    fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[tool::Tools]>,
    ) -> Result<Value, AdapterError> {
        let tools = transfer_response_tools(tools);
        let mut input_messages = Vec::with_capacity(contexts.len());
        for ctx in contexts {
            match ctx.role {
                Role::Assistant => input_messages.extend(assistant_items(ctx)),
                Role::Tool => input_messages.extend(tool_items(ctx)),
                _ => input_messages.push(message_item(ctx.role, input_content(ctx)?)),
            }
        }

        let req = ResponseRequest {
            model: Some(model.name.clone()),
            input: InputParam::Items(input_messages),
            stream: None,
            temperature: None,
            top_p: None,
            max_output_tokens: None,
            parallel_tool_calls: None,
            reasoning: None,
            background: None,
            context_management: None,
            conversation: None,
            include: None,
            instructions: None,
            max_tool_calls: None,
            metadata: None,
            previous_response_id: None,
            prompt: None,
            prompt_cache_key: None,
            prompt_cache_retention: None,
            safety_identifier: None,
            service_tier: None,
            store: None,
            stream_options: None,
            text: None,
            tool_choice: None,
            tools,
            top_logprobs: None,
            truncation: None,
            access_programs: None,
            image: None,
            moderation: None,
            prompt_cache_options: None,
            user: None,
        };
        with_config(&req, model.config.as_ref())
    }

    async fn send(&self, model: &Model, body: Value) -> Result<Message, AdapterError> {
        let data = once(self.endpoint(), model, &body).await?;
        response_of(&data)
    }

    async fn send_stream(
        &self,
        model: &Model,
        body: Value,
    ) -> Result<impl Stream<Item = Result<Chunk, ProviderError>>, ProviderError> {
        stream(self.endpoint(), model, &body, chunk_of).await
    }
}

fn response_of(data: &[u8]) -> Result<Message, AdapterError> {
    let response: Response = serde_json::from_slice(data)?;
    log::debug!(
        "[raw completion] id: {}, bytes: {}",
        response.id,
        data.len()
    );
    let mut content = Vec::with_capacity(response.output.len());
    for output in response.output {
        match output {
            OutputItem::ResponseOutputMessage(msg) => {
                let text: String = msg
                    .content
                    .into_iter()
                    .map(|part| match part {
                        ResponseOutput::ResponseOutputText(output_text) => output_text.text,
                        ResponseOutput::ResponseOutputRefusal(refusal) => refusal.refusal,
                    })
                    .collect();
                if !text.is_empty() {
                    content.push(Content::Text { content: text });
                }
            }
            OutputItem::Reasoning(reason) => {
                let text = reason
                    .content
                    .as_ref()
                    .map(|parts| {
                        parts
                            .iter()
                            .map(|part| part.text.as_str())
                            .collect::<String>()
                    })
                    .unwrap_or_default();
                let signature = serde_json::to_string(&reason).ok();
                if signature.is_some() || !text.is_empty() {
                    content.push(Content::Reasoning {
                        content: text,
                        signature,
                    });
                }
            }
            OutputItem::FunctionCall(call) => {
                content.push(Content::ToolCall {
                    call_id: call.call_id,
                    call_name: call.name,
                    call_arguments: call.arguments,
                });
            }
            OutputItem::ImageGenerationCall(call) => {
                if let Some(image) = call.result.filter(|result| !result.is_empty()) {
                    content.push(Content::Image { content: image });
                }
            }
            _ => {}
        }
    }
    Ok(Message {
        role: Role::Assistant,
        content,
        meta: Meta {
            created_at: Some(response.created_at),
            usage: response.usage.map(usage_from),
        },
    })
}

pub(crate) fn chunk_of(event: &Event) -> Result<Option<Delta>, AdapterError> {
    let frame: ResponseStream = serde_json::from_str(&event.data)?;
    let kind = frame.r#type.as_str();

    let mut meta = Meta {
        created_at: frame.response.as_ref().map(|response| response.created_at),
        usage: None,
    };
    if matches!(kind, "response.completed" | "response.incomplete") {
        meta.usage = frame
            .response
            .and_then(|response| response.usage)
            .map(usage_from);
    }

    let mut parts = Vec::new();

    if let Some(index) = frame.output_index {
        match kind {
            "response.output_text.delta" => {
                if let Some(content) = frame.delta.filter(|content| !content.is_empty()) {
                    parts.push((index, Content::Text { content }));
                }
            }
            "response.reasoning_text.delta" => {
                if let Some(content) = frame.delta.filter(|content| !content.is_empty()) {
                    parts.push((
                        index,
                        Content::Reasoning {
                            content,
                            signature: None,
                        },
                    ));
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(call_arguments) = frame.delta.filter(|fragment| !fragment.is_empty()) {
                    parts.push((
                        index,
                        Content::ToolCall {
                            call_id: String::new(),
                            call_name: String::new(),
                            call_arguments,
                        },
                    ));
                }
            }
            "response.output_item.added" => {
                if let Some(OutputItem::FunctionCall(call)) = frame.item {
                    parts.push((
                        index,
                        Content::ToolCall {
                            call_id: call.call_id,
                            call_name: call.name,
                            call_arguments: String::new(),
                        },
                    ));
                }
            }
            "response.output_item.done" => match frame.item {
                Some(OutputItem::ImageGenerationCall(call)) => {
                    if let Some(content) = call.result.filter(|result| !result.is_empty()) {
                        parts.push((index, Content::Image { content }));
                    }
                }
                Some(OutputItem::Reasoning(reason)) => {
                    if let Ok(signature) = serde_json::to_string(&reason) {
                        parts.push((
                            index,
                            Content::Reasoning {
                                content: String::new(),
                                signature: Some(signature),
                            },
                        ));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    let delta = Delta { parts, meta };

    Ok((!delta.is_empty()).then_some(delta))
}

fn usage_from(usage: TokenUsage) -> Usage {
    let details = usage.input_tokens_details;
    Usage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cached_input_tokens: details.as_ref().and_then(|details| details.cached_tokens),
        cache_write_tokens: details
            .as_ref()
            .and_then(|details| details.cache_write_tokens),
    }
}

#[cfg(test)]
mod tests {
    use super::{OpenAIResponse, chunk_of, response_of};
    use crate::adapter::{AdapterType, ChatAdapter};
    use crate::eventsource::Event;
    use crate::message::Delta;
    use crate::message::{Content, Message, Role};
    use crate::model::Model;
    use crate::tool::Tools;

    /// 构造一个走 responses 接口的模型描述
    fn model() -> Model {
        Model::new(
            "gpt-5.4",
            AdapterType::OpenAIResponse,
            "https://api.openai.com",
            "sk-test",
        )
    }

    /// 构造一个走 responses 接口、带请求配置的模型描述
    fn model_with_config() -> Model {
        Model {
            config: serde_json::json!({
                "stream": true,
                "reasoning": { "effort": "high" },
                "model": "gpt-5.4-mini",
                "temperature": 0.3,
                "thinking": { "type": "enabled" }
            })
            .as_object()
            .cloned(),
            ..model()
        }
    }

    fn body_of(model: &Model, contexts: &[Message], tools: Option<&[Tools]>) -> serde_json::Value {
        OpenAIResponse
            .body(model, contexts, tools)
            .expect("construct")
    }

    #[test]
    fn the_responses_request_carries_an_input_array() {
        let body = body_of(
            &model(),
            &[Message::new(Role::User, vec![Content::new_text("hello")])],
            None,
        );
        assert_eq!(body["model"], serde_json::json!("gpt-5.4"));
        assert!(
            body.get("input").is_some(),
            "the responses API uses the field input, not messages"
        );
    }

    #[test]
    fn the_responses_config_is_merged_into_the_request() {
        let body = body_of(&model_with_config(), &[], None);
        assert_eq!(
            body["temperature"],
            serde_json::json!(0.3),
            "known fields are overridden by the config"
        );
        assert_eq!(
            body["model"],
            serde_json::json!("gpt-5.4-mini"),
            "explicitly set fields are overridden all the same"
        );
        assert_eq!(
            body["thinking"],
            serde_json::json!({ "type": "enabled" }),
            "unknown fields are merged in too: this is the opening for intermediary vendors' extensions"
        );
        assert_eq!(
            body["reasoning"]["effort"],
            serde_json::json!("high"),
            "config supplies the wire shape of the field it overrides"
        );
        assert!(
            body.get("input").is_some(),
            "merging must not corrupt the request body itself"
        );
    }

    #[test]
    fn a_whole_responses_body_becomes_one_message() {
        let message = response_of(
                r#"{"id":"x","object":"response","created_at":7,"model":"m","status":"completed",
                     "output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed",
                                "content":[{"type":"output_text","text":"hello","annotations":[]}]}],
                     "parallel_tool_calls":false,"temperature":0.0,"top_p":0.0,
                     "usage":{"input_tokens":120,"output_tokens":45,"total_tokens":165}}"#
                    .as_bytes(),
            )
            .expect("parse");
        assert_eq!(message.role, Role::Assistant);
        assert_eq!(
            serde_json::to_value(&message.content).expect("serialize"),
            serde_json::json!([{ "kind": "text", "content": "hello" }]),
            "text in the response body must land on the unified content shape"
        );
        assert_eq!(
            message.meta.usage.expect("carry the usage").input_tokens,
            120
        );
        assert_eq!(
            message.meta.usage.expect("carry the usage").output_tokens,
            45
        );
    }

    fn decode(data: &str) -> Option<Delta> {
        chunk_of(&Event {
            data: data.to_string(),
            ..Default::default()
        })
        .expect("parse")
    }

    #[test]
    fn a_responses_output_item_added_chunk_carries_a_tool_call() {
        let delta = decode(
            r#"{"type":"response.output_item.added","sequence_number":1,"output_index":0,
                "item":{"id":"fc_1","type":"function_call","status":"in_progress",
                        "arguments":"","call_id":"call_1","name":"get_weather"}}"#,
        )
        .expect("carry the opened call");

        assert_eq!(
            delta.parts,
            vec![(
                0,
                Content::ToolCall {
                    call_id: "call_1".to_string(),
                    call_name: "get_weather".to_string(),
                    call_arguments: String::new()
                }
            )]
        );
    }

    #[test]
    fn a_responses_argument_delta_chunk_carries_the_fragment() {
        let delta = decode(
            r#"{"type":"response.function_call_arguments.delta","sequence_number":1,
                "delta":"{\"area\":\"Shanghai\"}","item_id":"fc_1","output_index":0}"#,
        )
        .expect("carry the fragment");

        assert_eq!(
            delta.parts,
            vec![(
                0,
                Content::ToolCall {
                    call_id: String::new(),
                    call_name: String::new(),
                    call_arguments: "{\"area\":\"Shanghai\"}".to_string()
                }
            )],
            "the raw arguments must be handed over; concatenation is the block layer's job"
        );
    }

    #[test]
    fn a_responses_argument_delta_names_the_item_opened_before_it() {
        let opened = decode(
            r#"{"type":"response.output_item.added","sequence_number":1,"output_index":0,
                "item":{"id":"fc_1","type":"function_call","status":"in_progress",
                        "arguments":"","call_id":"call_1","name":"get_weather"}}"#,
        )
        .expect("carry the opened call");
        let fragment = decode(
            r#"{"type":"response.function_call_arguments.delta","sequence_number":2,
                "delta":"{\"area\":\"Shanghai\"}","item_id":"fc_1","output_index":0}"#,
        )
        .expect("carry the fragment");

        assert_eq!(
            opened.parts[0].0, fragment.parts[0].0,
            "both frames name the same output item, which is what pairs them"
        );
        assert_eq!(
            fragment.parts[0].1,
            Content::ToolCall {
                call_id: String::new(),
                call_name: String::new(),
                call_arguments: "{\"area\":\"Shanghai\"}".to_string()
            },
            "the delta carries only its own fragment and names the block by output index"
        );
    }

    #[test]
    fn a_completed_chunk_carries_the_usage() {
        let delta = decode(
            r#"{"type":"response.completed","sequence_number":1,
                "response":{"id":"r","object":"response",
                "created_at":1,"model":"m","status":"completed","output":[],
                "parallel_tool_calls":false,"temperature":0.0,"top_p":0.0,
                "usage":{"input_tokens":146,"output_tokens":51,"total_tokens":197,
                         "input_tokens_details":{"cached_tokens":128,"cache_write_tokens":9}}}}"#,
        )
        .expect("carry usage on completion");

        assert!(delta.parts.is_empty(), "a completion carries no content");
        assert_eq!(delta.meta.usage.map(|usage| usage.output_tokens), Some(51));
        assert_eq!(
            delta.meta.usage.and_then(|usage| usage.cached_input_tokens),
            Some(128)
        );
        assert_eq!(
            delta.meta.usage.and_then(|usage| usage.cache_write_tokens),
            Some(9)
        );
    }

    #[test]
    fn an_image_is_taken_from_the_finished_item_and_not_from_a_partial_frame() {
        let partial = decode(
            r#"{"type":"response.image_generation_call.partial_image","sequence_number":1,
                "output_index":0,"partial_image_index":0,"partial_image_b64":"QUJD"}"#,
        );
        assert!(partial.is_none(), "a partial image is not a block");

        let done = decode(
            r#"{"type":"response.output_item.done","sequence_number":2,"output_index":0,
                "item":{"id":"img_1","type":"image_generation_call","status":"completed",
                        "result":"QUJD"}}"#,
        )
        .expect("carry the finished image");
        assert_eq!(
            done.parts,
            vec![(
                0,
                Content::Image {
                    content: "QUJD".to_string()
                }
            )]
        );
    }

    #[test]
    fn an_event_type_the_adapter_does_not_know_yields_nothing() {
        // responses 接口的事件类型很多，不认识的事件必须跳过，不能让整条流失败
        assert!(
            decode(r#"{"type":"response.some_future_thing","sequence_number":1}"#).is_none(),
            "unknown events must be skipped, not fail the stream"
        );
    }

    #[test]
    fn an_assistant_turn_keeps_reasoning_text_and_tool_calls() {
        let body = body_of(&model(), &[Message::new( Role::Assistant, vec![ Content::Reasoning { content: String::new(), signature: Some( serde_json::json!({ "id": "rs_1", "type": "reasoning", "summary": [], "content": [{"type": "reasoning_text", "text": "需要先拿到清单"}] }) .to_string(), ), }, Content::Text { content: "先看目录".into(), }, Content::ToolCall { call_id: "call_1".into(), call_name: "m_fs__list_home".into(), call_arguments: "{}".into(), }, ], )], None,);
        let input = body["input"].as_array().expect("input is an array");
        assert_eq!(input[0]["type"], serde_json::json!("reasoning"));
        assert_eq!(input[0]["id"], serde_json::json!("rs_1"));
        assert_eq!(input[0]["summary"], serde_json::json!([]));
        assert_eq!(
            input[0]["content"][0]["type"],
            serde_json::json!("reasoning_text")
        );
        assert_eq!(
            input[0]["content"][0]["text"],
            serde_json::json!("需要先拿到清单")
        );
        assert_eq!(input[1]["role"], serde_json::json!("assistant"));
        assert_eq!(
            input[1]["content"][0]["type"],
            serde_json::json!("output_text")
        );
        assert_eq!(
            input[1]["content"][0]["text"],
            serde_json::json!("先看目录")
        );
        assert_eq!(input[2]["type"], serde_json::json!("function_call"));
        assert_eq!(input[2]["call_id"], serde_json::json!("call_1"));
    }

    #[test]
    fn assistant_text_without_a_reasoning_id_reaches_the_input() {
        let body = body_of(
            &model(),
            &[Message::new(
                Role::Assistant,
                vec![
                    Content::Reasoning {
                        content: "没有标识的推理".into(),
                        signature: None,
                    },
                    Content::Text {
                        content: "回答".into(),
                    },
                ],
            )],
            None,
        );
        let input = body["input"].as_array().expect("input is an array");
        assert_eq!(input.len(), 1, "没有标识的推理项目无法回传");
        assert_eq!(
            input[0]["content"][0]["type"],
            serde_json::json!("output_text")
        );
    }

    #[test]
    fn a_file_source_becomes_an_input_file_with_a_data_url() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("report.pdf");
        std::fs::write(&path, b"%PDF").expect("write");

        let body = body_of(
            &model(),
            &[Message::new(
                Role::User,
                vec![Content::new_file_source(path.to_str().expect("utf-8 path"))],
            )],
            None,
        );

        let input = body["input"].as_array().expect("input is an array");
        assert_eq!(
            input[0]["content"][0]["type"],
            serde_json::json!("input_file")
        );
        assert_eq!(
            input[0]["content"][0]["file_data"],
            serde_json::json!("data:application/pdf;base64,JVBERg==")
        );
        assert_eq!(
            input[0]["content"][0]["filename"],
            serde_json::json!("report.pdf")
        );
    }

    #[test]
    fn an_unreadable_source_refuses_the_request() {
        let error = OpenAIResponse
            .body(
                &model(),
                &[Message::new(
                    Role::User,
                    vec![Content::new_file_source("relative/report.pdf")],
                )],
                None,
            )
            .expect_err("refuse to send a request without the file");

        assert!(matches!(error, crate::error::AdapterError::File(_)));
    }
}
