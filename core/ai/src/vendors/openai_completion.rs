use super::schema::openai_completion::{
    ChatCompletion, ChatCompletionContentPartImage, ChatCompletionContentPartInputAudio,
    ChatCompletionMessageAudio, ChatCompletionMessageFunctionToolCall,
    ChatCompletionMessageFunctionToolCallFunction, ChatCompletionMessageParam,
    ChatCompletionMessageToolCall, ChatCompletionRequest, ChatCompletionStreamOptions,
    ChatCompletionStreamResponseDelta, ChatCompletionTool, ChatStreamCompletion,
    Content as WireContent, ContentObject, FileContentPart, TokenUsage, ToolCallRequest,
    ToolCallRequestParams,
};
use super::{once, stream, with_config};
use crate::adapter::{ChatAdapter, Chunk};
use crate::error::{AdapterError, ProviderError};
use crate::eventsource::Event;
use crate::file::FileContent;
use crate::message::{Content, Delta, Message, Meta, Role, Usage};
use crate::model::Model;
use crate::tool::Tools;
use futures::Stream;
use serde_json::Value;

pub struct OpenAICompletion;

fn usage_from(usage: TokenUsage) -> Usage {
    let details = usage.prompt_tokens_details;
    Usage {
        input_tokens: usage.prompt_tokens,
        output_tokens: usage.completion_tokens,
        cached_input_tokens: details.as_ref().and_then(|details| details.cached_tokens),
        cache_write_tokens: details
            .as_ref()
            .and_then(|details| details.cache_write_tokens),
    }
}

#[async_trait::async_trait]
impl ChatAdapter for OpenAICompletion {
    fn endpoint(&self) -> &'static str {
        "/chat/completions"
    }

    fn body(
        &self,
        model: &Model,
        contexts: &[Message],
        tools: Option<&[Tools]>,
    ) -> Result<Value, AdapterError> {
        let tools = transform_tools(tools);

        let mut input_messages = Vec::with_capacity(contexts.len());
        for ctx in contexts {
            let mut parts = Vec::new();
            let mut tool_calls = Vec::new();
            let mut reasoning_content = None;
            if ctx.role == Role::Tool {
                for content in &ctx.content {
                    let Content::ToolResult { call_id, content } = content else {
                        log::warn!(
                            "message filtered, only tool results are allowed. role: {}",
                            ctx.role
                        );
                        continue;
                    };
                    input_messages.push(ChatCompletionMessageParam {
                        content: Some(WireContent::Text(content.to_string())),
                        role: Role::Tool,
                        name: None,
                        audio: None,
                        reasoning_content: None,
                        refusal: None,
                        function_call: None,
                        tool_calls: None,
                        tool_call_id: Some(call_id.clone()),
                    });
                }
                continue;
            }
            for content in &ctx.content {
                match content {
                    Content::Text { content } => parts.push(text_object(content)),
                    Content::Image { content } => parts.push(image_object(content)),
                    Content::Audio {
                        content,
                        format,
                        source,
                        ..
                    } => {
                        if !content.is_empty() {
                            parts.push(audio_object(content, format));
                        } else if let Some(source) = source {
                            let file = FileContent::read_sync(source)?;
                            let format = format.clone().or_else(|| format_of(source));
                            parts.push(audio_object(&file.base64, &format));
                        }
                    }
                    Content::File {
                        content, source, ..
                    } => {
                        if let Some(content) = content {
                            parts.push(file_object(content, None));
                        } else if let Some(source) = source {
                            let file = FileContent::read_sync(source)?;
                            parts.push(file_object(&file.data_url(), Some(&file.name)));
                        }
                    }
                    Content::Reasoning { content, .. } => {
                        reasoning_content = Some(content.clone());
                    }
                    Content::ToolCall {
                        call_id,
                        call_name,
                        call_arguments,
                    } => tool_calls.push(ChatCompletionMessageToolCall::Function(
                        ChatCompletionMessageFunctionToolCall {
                            id: call_id.clone(),
                            function: ChatCompletionMessageFunctionToolCallFunction {
                                name: Some(call_name.clone()),
                                arguments: Some(call_arguments.clone()),
                            },
                            r#type: String::from("function"),
                        },
                    )),
                    Content::ToolResult { .. } => {
                        log::warn!(
                            "message filtered, tool results need the tool role. role: {}",
                            ctx.role
                        );
                    }
                }
            }
            input_messages.push(ChatCompletionMessageParam {
                content: content_of(parts),
                role: ctx.role,
                name: None,
                audio: None,
                reasoning_content,
                refusal: None,
                function_call: None,
                tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
                tool_call_id: None,
            });
        }

        let req = ChatCompletionRequest {
            model: model.name.clone(),
            messages: input_messages,
            temperature: None,
            top_p: None,
            max_completion_tokens: None,
            max_tokens: None,
            stream: None,
            presence_penalty: None,
            frequency_penalty: None,
            parallel_tool_calls: None,
            reasoning_effort: None,
            audio: None,
            logit_bias: None,
            logprobs: None,
            metadata: None,
            moderation: None,
            modalities: None,
            n: Some(1),
            prediction: None,
            prompt_cache_key: None,
            prompt_cache_retention: None,
            prompt_cache_options: None,
            response_format: None,
            safety_identifier: None,
            seed: None,
            service_tier: None,
            stop: None,
            store: None,
            stream_options: Some(ChatCompletionStreamOptions {
                include_usage: Some(true),
                include_obfuscation: None,
            }),
            tool_choice: None,
            tools,
            top_logprobs: None,
            user: None,
            verbosity: None,
            web_search_options: None,
            functions: None,
            function_call: None,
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
    let completion: ChatCompletion = serde_json::from_slice(data)?;
    log::debug!(
        "[raw completion] id: {}, bytes: {}",
        completion.id,
        data.len()
    );
    let mut content = Vec::with_capacity(4);
    if let Some(choice) = completion.choices.into_iter().next() {
        let msg = choice.message;
        if let Some(reasoning) = msg.reasoning_content.filter(|content| !content.is_empty()) {
            content.push(Content::Reasoning {
                content: reasoning,
                signature: None,
            });
        }
        let (transcript, audio) = match msg.audio {
            Some(ChatCompletionMessageAudio {
                data, transcript, ..
            }) => (
                transcript,
                data.filter(|data| !data.is_empty())
                    .map(|content| Content::Audio {
                        source: None,
                        content,
                        format: None,
                        transcript: None,
                        extra: None,
                    }),
            ),
            None => (None, None),
        };
        let text = msg.content.unwrap_or_default();
        let text = if text.is_empty() {
            transcript.unwrap_or_default()
        } else {
            text
        };
        if !text.is_empty() {
            content.push(Content::Text { content: text });
        }
        if let Some(audio) = audio {
            content.push(audio);
        }
        for tool in msg.tool_calls.unwrap_or_default() {
            let (call_id, call_name, call_arguments) = match tool {
                ChatCompletionMessageToolCall::Function(tool) => (
                    tool.id,
                    tool.function.name.unwrap_or_default(),
                    tool.function.arguments.unwrap_or_default(),
                ),
                ChatCompletionMessageToolCall::Custom(tool) => {
                    (tool.id, tool.custom.name, tool.custom.input)
                }
            };
            content.push(Content::ToolCall {
                call_id,
                call_name,
                call_arguments,
            });
        }
    }
    Ok(Message {
        role: Role::Assistant,
        content,
        meta: Meta {
            created_at: Some(completion.created),
            usage: completion.usage.map(usage_from),
        },
    })
}

pub(crate) fn chunk_of(event: &Event) -> Result<Option<Delta>, AdapterError> {
    let completion: ChatStreamCompletion = serde_json::from_str(&event.data)?;

    let meta = Meta {
        created_at: Some(completion.created),
        usage: completion.usage.map(usage_from),
    };

    let mut parts = Vec::new();

    for choice in completion.choices {
        let index = choice.index;
        let mut delta: ChatCompletionStreamResponseDelta = choice.delta;
        let transcript = delta
            .audio
            .as_mut()
            .and_then(|audio| audio.transcript.take())
            .filter(|transcript| !transcript.is_empty());
        if let Some(content) = delta
            .content
            .filter(|content| !content.is_empty())
            .or(transcript)
        {
            parts.push((index, Content::Text { content }));
        }
        if let Some(content) = delta
            .reasoning_content
            .filter(|content| !content.is_empty())
        {
            parts.push((
                index,
                Content::Reasoning {
                    content,
                    signature: None,
                },
            ));
        }
        if let Some(audio) = delta.audio {
            let content = audio.data.unwrap_or_default();
            if !content.is_empty() {
                parts.push((
                    index,
                    Content::Audio {
                        source: None,
                        content,
                        format: None,
                        transcript: audio.transcript,
                        extra: None,
                    },
                ));
            }
        }
        for chunk in delta.tool_calls.unwrap_or_default() {
            let (call_name, call_arguments) = chunk
                .function
                .map(|function| {
                    (
                        function.name.unwrap_or_default(),
                        function.arguments.unwrap_or_default(),
                    )
                })
                .unwrap_or_default();
            parts.push((
                chunk.index,
                Content::ToolCall {
                    call_id: chunk.id.unwrap_or_default(),
                    call_name,
                    call_arguments,
                },
            ));
        }
    }
    let delta = Delta { parts, meta };
    Ok((!delta.is_empty()).then_some(delta))
}

fn text_object(content: &str) -> ContentObject {
    ContentObject {
        r#type: String::from("text"),
        text: Some(content.to_owned()),
        image_url: None,
        input_audio: None,
        file: None,
        refusal: None,
        prompt_cache_breakpoint: None,
    }
}

fn image_object(content: &str) -> ContentObject {
    ContentObject {
        r#type: String::from("image_url"),
        text: None,
        image_url: Some(ChatCompletionContentPartImage {
            url: content.to_owned(),
            detail: Some("auto".to_string()),
        }),
        input_audio: None,
        file: None,
        refusal: None,
        prompt_cache_breakpoint: None,
    }
}

fn audio_object(content: &str, format: &Option<String>) -> ContentObject {
    ContentObject {
        r#type: String::from("input_audio"),
        text: None,
        image_url: None,
        input_audio: Some(ChatCompletionContentPartInputAudio {
            data: content.to_owned(),
            format: format.clone().unwrap_or_default(),
        }),
        file: None,
        refusal: None,
        prompt_cache_breakpoint: None,
    }
}

fn file_object(content: &str, filename: Option<&str>) -> ContentObject {
    ContentObject {
        r#type: String::from("file"),
        text: None,
        file: Some(FileContentPart {
            file_data: Some(content.to_owned()),
            file_id: None,
            filename: filename.map(str::to_owned),
        }),
        input_audio: None,
        image_url: None,
        refusal: None,
        prompt_cache_breakpoint: None,
    }
}

fn format_of(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_lowercase)
}

/// 单段文本不带数组，多段内容保留顺序
fn content_of(mut parts: Vec<ContentObject>) -> Option<WireContent> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 && parts[0].r#type == "text" {
        return Some(WireContent::Text(parts.remove(0).text.unwrap_or_default()));
    }
    Some(WireContent::Objects(parts))
}

fn transform_tools(tools: Option<&[Tools]>) -> Option<Vec<ChatCompletionTool>> {
    tools.map(|tools| {
        tools
            .iter()
            .map(|tool| match tool {
                Tools::Function(func_tool) => ChatCompletionTool::Function(ToolCallRequest {
                    r#type: String::from("function"),
                    function: ToolCallRequestParams {
                        name: func_tool.name.clone(),
                        description: func_tool.description.clone(),
                        parameters: func_tool.parameters.clone(),
                        strict: func_tool.strict,
                    },
                }),
            })
            .collect::<Vec<ChatCompletionTool>>()
    })
}

#[cfg(test)]
mod tests {
    use super::{OpenAICompletion, chunk_of, response_of};
    use crate::adapter::{AdapterType, ChatAdapter};
    use crate::eventsource::Event;
    use crate::message::Delta;
    use crate::message::{Content, Message, Role, Usage};
    use crate::model::Model;
    use crate::tool::{FunctionTool, Tools};

    /// 构造一个走 chat completions 的模型描述
    fn model() -> Model {
        Model {
            config: serde_json::json!({ "stream": true }).as_object().cloned(),
            ..Model::new(
                "deepseek-chat",
                AdapterType::OpenAICompletion,
                "https://api.deepseek.com",
                "sk-test",
            )
        }
    }

    /// 构造一个带请求配置的模型描述
    fn model_with_config() -> Model {
        Model {
            config: serde_json::json!({
                "stream": true,
                "reasoning": "high",
                "n": 3,
                "temperature": 0.3,
                "thinking": { "type": "enabled" }
            })
            .as_object()
            .cloned(),
            ..model()
        }
    }

    fn body_of(model: &Model, contexts: &[Message], tools: Option<&[Tools]>) -> serde_json::Value {
        OpenAICompletion
            .body(model, contexts, tools)
            .expect("construct")
    }

    #[test]
    fn the_request_carries_the_model_and_its_config() {
        let body = body_of(
            &model(),
            &[Message::new(Role::User, vec![Content::new_text("hello")])],
            None,
        );
        assert_eq!(body["model"], serde_json::json!("deepseek-chat"));
        assert_eq!(body["stream"], serde_json::json!(true));
        assert_eq!(body["messages"][0]["role"], serde_json::json!("user"));
        assert_eq!(body["messages"][0]["content"], serde_json::json!("hello"));
    }

    #[test]
    fn a_tool_call_becomes_a_tool_calls_array() {
        let body = body_of(
            &model(),
            &[Message::new(
                Role::Assistant,
                vec![Content::ToolCall {
                    call_id: "call_1".into(),
                    call_name: "get_weather".into(),
                    call_arguments: "{\"city\":\"SF\"}".into(),
                }],
            )],
            None,
        );
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["id"],
            serde_json::json!("call_1")
        );
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["function"]["name"],
            serde_json::json!("get_weather")
        );
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["function"]["arguments"],
            serde_json::json!("{\"city\":\"SF\"}"),
            "the raw arguments are passed through; the adapter does not parse them"
        );
    }

    #[test]
    fn a_tool_result_becomes_a_tool_role_message() {
        let body = body_of(
            &model(),
            &[Message::new(
                Role::Tool,
                vec![Content::new_tool_result(
                    "call_1",
                    serde_json::json!("22 degrees"),
                )],
            )],
            None,
        );
        assert_eq!(body["messages"][0]["role"], serde_json::json!("tool"));
        assert_eq!(
            body["messages"][0]["tool_call_id"],
            serde_json::json!("call_1")
        );
    }

    #[test]
    fn the_declared_tools_reach_the_request() {
        let tools = vec![Tools::Function(FunctionTool {
            name: "get_weather".into(),
            description: Some("look up the weather".into()),
            parameters: Some(serde_json::json!({ "type": "object" })),
            strict: Some(true),
        })];
        let body = body_of(&model(), &[], Some(&tools));
        assert_eq!(body["tools"][0]["type"], serde_json::json!("function"));
        assert_eq!(
            body["tools"][0]["function"]["name"],
            serde_json::json!("get_weather")
        );
    }

    #[test]
    fn a_declared_model_without_tools_sends_no_array() {
        let body = body_of(&model(), &[], None);
        assert!(
            body.get("tools").is_none_or(|tools| tools.is_null()),
            "a tool-less model must not send an empty array: some providers treat it as \"tool calls forbidden\""
        );
    }

    #[test]
    fn the_declared_config_is_merged_into_the_request() {
        let body = body_of(&model_with_config(), &[], None);
        assert_eq!(
            body["temperature"],
            serde_json::json!(0.3),
            "known fields are overridden by the config"
        );
        assert_eq!(
            body["n"],
            serde_json::json!(3),
            "explicitly set fields are overridden all the same"
        );
        assert_eq!(
            body["thinking"],
            serde_json::json!({ "type": "enabled" }),
            "unknown fields are merged in too: this is the opening for intermediary vendors' extensions"
        );
        assert_eq!(
            body["reasoning"],
            serde_json::json!("high"),
            "config values are merged as they are: the adapter applies no mapping of its own"
        );
        assert_eq!(
            body["stream"],
            serde_json::json!(true),
            "every config key is merged, the streaming flag included"
        );
    }

    #[test]
    fn a_whole_response_becomes_one_message_with_its_usage() {
        let message = response_of(
                r#"{"id":"x","object":"chat.completion","created":7,"model":"m",
                     "choices":[{"index":0,
                                 "message":{"role":"assistant","content":"hello"},
                                 "finish_reason":"stop"}],
                     "usage":{"prompt_tokens":120,"completion_tokens":45,"total_tokens":165,
                              "prompt_tokens_details":{"cached_tokens":90,"cache_write_tokens":12}}}"#
                    .as_bytes(),
            )
            .expect("parse");
        assert_eq!(message.role, Role::Assistant);
        assert_eq!(message.content.len(), 1);
        assert_eq!(
            message.meta.usage.expect("carry the usage").input_tokens,
            120
        );
        assert_eq!(
            message.meta.usage.expect("carry the usage").output_tokens,
            45
        );
        assert_eq!(
            message
                .meta
                .usage
                .expect("carry the usage")
                .cached_input_tokens,
            Some(90)
        );
        assert_eq!(
            message
                .meta
                .usage
                .expect("carry the usage")
                .cache_write_tokens,
            Some(12)
        );
        assert_eq!(message.meta.created_at, Some(7));
        let json = serde_json::to_value(&message).expect("serialize");
        assert_eq!(
            json["created_at"], 7,
            "meta must be flattened into the message"
        );
        assert_eq!(json["usage"]["input_tokens"], 120);
        assert!(
            json.get("meta").is_none(),
            "meta must not nest under its own key"
        );
    }

    fn decode(data: &str) -> Option<Delta> {
        chunk_of(&Event {
            data: data.to_string(),
            ..Default::default()
        })
        .expect("parse")
    }

    fn fragment_of(delta: &Delta, index: i32) -> &Content {
        delta
            .parts
            .iter()
            .find_map(|(at, body)| (*at == index).then_some(body))
            .expect("a fragment at the index")
    }

    #[test]
    fn a_stream_chunk_becomes_a_text_fragment() {
        let delta = decode(
            r#"{"id":"x","object":"chat.completion.chunk","created":7,"model":"m",
                "choices":[{"index":0,"delta":{"content":"world"},"finish_reason":null}]}"#,
        )
        .expect("carry the fragment");
        assert_eq!(
            fragment_of(&delta, 0),
            &Content::Text {
                content: "world".to_string()
            }
        );
    }

    #[test]
    fn a_streamed_tool_call_splits_into_two_fragments_that_the_block_layer_joins() {
        // 适配器只解出每一片，不负责拼接
        let first = decode(
            r#"{"id":"x","object":"chat.completion.chunk","created":7,"model":"m",
                "choices":[{"index":0,"delta":{"tool_calls":[
                    {"index":0,"id":"call_1","type":"function",
                     "function":{"name":"get_weather","arguments":""}}]},
                "finish_reason":null}]}"#,
        )
        .expect("carry the opened call");
        let second = decode(
            r#"{"id":"x","object":"chat.completion.chunk","created":7,"model":"m",
                "choices":[{"index":0,"delta":{"tool_calls":[
                    {"index":0,"function":{"name":"","arguments":"{\"city\":\"SF\"}"}}]},
                "finish_reason":null}]}"#,
        )
        .expect("carry the argument fragment");

        assert_eq!(
            fragment_of(&first, 0),
            &Content::ToolCall {
                call_id: "call_1".to_string(),
                call_name: "get_weather".to_string(),
                call_arguments: String::new()
            }
        );
        assert_eq!(
            fragment_of(&second, 0),
            &Content::ToolCall {
                call_id: String::new(),
                call_name: String::new(),
                call_arguments: "{\"city\":\"SF\"}".to_string()
            }
        );
    }

    #[test]
    fn the_usage_only_chunk_has_no_choices_and_still_parses() {
        // 流末尾的一条事件只带 `usage`，属于常态
        let delta = decode(
            r#"{"id":"x","object":"chat.completion.chunk","created":7,"model":"m",
                "choices":[],"usage":{"prompt_tokens":146,"completion_tokens":81,"total_tokens":227,
                                      "prompt_tokens_details":{"cached_tokens":128}}}"#,
        )
        .expect("carry the usage");

        assert!(delta.parts.is_empty());
        assert_eq!(
            delta.meta.usage,
            Some(Usage {
                input_tokens: 146,
                output_tokens: 81,
                cached_input_tokens: Some(128),
                ..Default::default()
            }),
            "usage is the payload of core/message.seal"
        );
    }

    #[test]
    fn a_completion_audio_delta_keeps_the_audio_item_id() {
        let delta = decode(
            r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m",
                "choices":[{"index":0,"delta":{"audio":{
                    "id":"audio_1","data":"QUJD","expires_at":99}}}]}"#,
        )
        .expect("carry the audio fragment");

        assert_eq!(
            fragment_of(&delta, 0),
            &Content::Audio {
                source: None,
                content: "QUJD".to_string(),
                format: None,
                transcript: None,
                extra: None,
            }
        );
    }

    #[test]
    fn a_completion_audio_transcript_becomes_text_when_nothing_else_does() {
        let delta = decode(
            r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m",
                "choices":[{"index":0,"delta":{"audio":{"transcript":"hello"}}}]}"#,
        )
        .expect("carry the transcript");

        assert_eq!(
            delta.parts,
            vec![(
                0,
                Content::Text {
                    content: "hello".to_string()
                }
            )],
            "a frame without audio bytes must not open an audio block"
        );
    }

    #[test]
    fn a_completion_argument_delta_carries_the_tool_index() {
        let delta = decode(
            r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m",
                "choices":[{"index":0,"delta":{"tool_calls":[
                    {"index":3,"function":{"arguments":"{\"city\""}}]}}]}"#,
        )
        .expect("carry the fragment");

        assert_eq!(
            delta.parts,
            vec![(
                3,
                Content::ToolCall {
                    call_id: String::new(),
                    call_name: String::new(),
                    call_arguments: "{\"city\"".to_string()
                }
            )],
            "the tool index is the identity the block layer pairs by"
        );
    }

    #[test]
    fn an_assistant_turn_keeps_its_text_beside_the_tool_calls() {
        let body = body_of(
            &model(),
            &[Message::new(
                Role::Assistant,
                vec![
                    Content::Text {
                        content: "先看目录".into(),
                    },
                    Content::ToolCall {
                        call_id: "call_1".into(),
                        call_name: "m_fs__list_home".into(),
                        call_arguments: "{}".into(),
                    },
                ],
            )],
            None,
        );
        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!("先看目录")
        );
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["id"],
            serde_json::json!("call_1")
        );
    }

    #[test]
    fn a_text_turn_keeps_its_reasoning_for_the_next_request() {
        let body = body_of(
            &model(),
            &[Message::new(
                Role::Assistant,
                vec![
                    Content::Reasoning {
                        content: "2+2".into(),
                        signature: None,
                    },
                    Content::Text {
                        content: "4".into(),
                    },
                ],
            )],
            None,
        );
        assert_eq!(body["messages"][0]["content"], serde_json::json!("4"));
        assert_eq!(
            body["messages"][0]["reasoning_content"],
            serde_json::json!("2+2")
        );
    }

    #[test]
    fn a_file_source_becomes_a_data_url_carrying_its_name() {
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

        assert_eq!(
            body["messages"][0]["content"][0]["file"]["file_data"],
            serde_json::json!("data:application/pdf;base64,JVBERg==")
        );
        assert_eq!(
            body["messages"][0]["content"][0]["file"]["filename"],
            serde_json::json!("report.pdf")
        );
    }

    #[test]
    fn an_audio_source_takes_its_format_from_the_suffix() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("clip.WAV");
        std::fs::write(&path, b"RIFF").expect("write");

        let body = body_of(
            &model(),
            &[Message::new(
                Role::User,
                vec![Content::new_audio_source(
                    path.to_str().expect("utf-8 path"),
                )],
            )],
            None,
        );

        assert_eq!(
            body["messages"][0]["content"][0]["input_audio"]["data"],
            serde_json::json!("UklGRg==")
        );
        assert_eq!(
            body["messages"][0]["content"][0]["input_audio"]["format"],
            serde_json::json!("wav")
        );
    }

    #[test]
    fn an_unreadable_source_refuses_the_request() {
        let error = OpenAICompletion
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
