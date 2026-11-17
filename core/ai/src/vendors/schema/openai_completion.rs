//! OpenAI Chat Completion API 数据结构
#![allow(dead_code)]

use crate::message::Role;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Clone, Default)]
pub struct ChatCompletionRequest {
    /// 对话消息列表
    pub messages: Vec<ChatCompletionMessageParam>,
    /// 用于生成响应的模型 ID
    pub model: String,
    /// 音频输出参数。当请求音频输出且 modalities 字段设为["audio"]时必需
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<ChatCompletionAudioParam>,
    /// 数值范围在-2.0 到 2.0 之间。正值会根据新词在文本中已有的出现频率进行惩罚，从而降低模型逐字重复相同内容的可能性
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    /// Hash<String, f64>
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logit_bias: Option<Value>,
    /// 是否返回输出 token 的对数概率
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logprobs: Option<bool>,
    /// 聊天完成中可以生成的最大 token 数量
    ///
    /// OpenAI 弃用[max_tokens]并改用该字段
    /// # TODO
    /// 适配器调整
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<i32>,
    /// 聊天完成中可以生成的最大 token 数量
    ///
    /// OpenAI 已弃用，使用[Self::max_completion_tokens]
    /// 国内模型使用该字段
    /// # TODO
    /// 适配器调整
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i32>,
    /// Hash<String, String>
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// 请求输入与生成输出的审核配置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moderation: Option<Value>,
    /// "text" or "audio", 语音多模态需要填此参数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modalities: Option<Vec<String>>,
    /// 为每条输入消息生成多少个聊天完成选项
    /// 最小值：1
    /// 最大值：128
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<i32>,
    /// 是否在工具使用期间启用并行函数调用
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// 静态预测输出内容，例如正在重新生成的文本文件的内容
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prediction: Option<PredictionContent>,
    /// 数值在 -2.0 到 2.0 之间。正值会根据新标记是否已在文本中出现过进行惩罚，从而增加模型讨论新话题的可能性
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    /// 用于缓存类似请求的响应，以提高缓存命中率
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// 提示缓存的保留策略
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_retention: Option<String>,
    /// 提示缓存选项
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_options: Option<PromptCacheOptions>,
    /// 开启推理模式
    ///
    /// TODO:
    /// DeepSeek 中需要转换为
    /// ```json
    /// {thinking:{type:"enabled"|"disabled"}}
    /// ```
    ///Siliconflow 中为
    /// ```json
    /// {enable_thinking:boolean}
    /// ```
    ///
    /// OpenAI 中可选值为[none], [minimal], [low], [medium], [high],[xhigh],[max]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 响应格式，默认为 text
    ///
    /// ```json
    /// {type: "text"|"json_object"}
    /// ```
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    /// 帮助检测滥用行为的最终用户的稳定标识符
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_identifier: Option<String>,
    /// 用于确定采样的随机种子
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// 处理请求时使用的服务层级
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// String 或 Vec<String>
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Value>,
    /// 是否存储这次补全，以便日后通过 API 检索
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// 若设置为 true，模型生成的响应数据将通过服务器发送事件（server-sent events）实时流式传输至客户端
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// stream:true 时生效
    ///
    /// 值为
    /// ```json
    /// {
    ///   include_obfuscation?:boolean,
    ///   // 如果设置此选项，在数据流结束前会额外传输一个数据块：[DONE]消息。该数据块中的 usage 字段会显示整个请求的 token 使用统计信息，而 choices 字段将始终为空数组
    ///   // 所有其他数据块也会包含 usage 字段，但其值为 null。注意：如果数据流中断，您可能无法接收到包含请求总 token 使用量的最终 usage 数据块
    ///   include_usage?:boolean
    /// }
    /// ```
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<ChatCompletionStreamOptions>,
    /// 采样温度应在 0 到 2 之间选择。较高的数值（如 0.8）会使输出更具随机性，而较低的数值（如 0.2）则会使输出更加聚焦和确定
    /// 通常建议调整温度参数或 top_p 参数，但不要同时调整两者
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// 控制模型调用何种工具（如有）
    ///
    /// none 表示模型不会调用任何工具，而是生成一条消息
    ///
    /// auto 表示模型可以选择生成消息或调用一个或多个工具
    ///
    /// required 表示模型必须调用一个或多个工具
    ///
    /// 通过指定特定工具（如 {"type": "function", "function": {"name": "my_function"}}）可强制模型调用该工具
    ///
    /// 当未提供工具时，默认值为 none。若存在可用工具，则默认值为 auto
    ///
    /// 可能的值：
    /// ```json
    /// 1. "none" or "auto" or "required"
    /// 2.
    /// {
    ///   allowed_tools: {
    ///      mode: "auto|required",
    ///   }
    ///   type: "allowed_tools"
    /// }
    /// 3.
    /// {
    ///   function: {
    ///      name: "function name",
    ///   }
    ///   type: "function"
    /// }
    /// 4.
    /// {
    ///   custom: {
    ///      name: "function name",
    ///   }
    ///   type: "custom"
    /// }
    ///
    /// ```
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    /// 模型可以调用的工具列表
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ChatCompletionTool>>,
    /// 每个位置返回的最可能 token 数量，取值 0 到 20
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_logprobs: Option<i32>,
    /// 一种替代温度采样的方法是核采样，在这种方法中，模型仅考虑那些累积概率达到 top_p 的候选 token
    /// 例如，当 top_p 设置为 0.1 时，模型只会考虑那些累计概率质量达到前 10% 的 token
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    /// 最终用户的稳定标识符
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// "low" 或 "medium" 或 "high"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verbosity: Option<String>,
    /// 此工具可在网络上搜索相关结果以用于生成回应
    ///
    /// 结构：
    /// ```json
    /// {
    ///   search_context_size?: "low|medium|high",
    ///   user_location?: {
    ///     approximate：{
    ///       city?: String,
    ///       country?: String,
    ///       region?: String,
    ///       timezone?: String,
    ///     },
    ///     type: "approximate",
    ///   },
    /// }
    /// ```
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_search_options: Option<Value>,
    /// 已弃用的函数声明，改为使用 [Self::tools]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functions: Option<Vec<ChatCompletionFunctions>>,
    /// 已弃用，改为使用 [Self::tool_choice]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function_call: Option<Value>,
}

/// stream:true 时的流式选项
#[derive(Debug, Serialize, Clone)]
pub struct ChatCompletionStreamOptions {
    /// 数据流结束前额外传输一个带总用量的数据块
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_usage: Option<bool>,
    /// 在流式增量事件上附加随机字符以规整载荷长度
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_obfuscation: Option<bool>,
}

/// 静态预测输出内容
#[derive(Debug, Serialize, Clone)]
pub struct PredictionContent {
    /// 固定为 "content"
    pub r#type: String,
    /// 生成时应匹配的内容
    pub content: Content,
}

#[derive(Debug, Serialize, Clone)]
pub struct ChatCompletionContentPartImage {
    /// 图片 url 或者 base64 编码的图片
    pub url: String,
    /// 可选值："auto","low","high"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
#[derive(Debug, Serialize, Clone)]
pub struct ChatCompletionContentPartInputAudio {
    /// base64 编码的音频数据
    pub data: String,
    /// 可选值："wav","mp3"
    pub format: String,
}
#[derive(Debug, Serialize, Clone)]
pub struct ChatCompletionAudioParam {
    /// 指定输出音频格式。必须是 wav、aac、mp3、flac、opus 或 pcm16 中的一种
    pub format: String,
    /// `String` 或者 `{id:String}`
    ///
    /// 模型用于回应的声音
    /// 支持的内置语音有 alloy、ash、ballad、coral、echo、fable、nova、onyx、sage、shimmer、marin 和 cedar
    /// 您也可以提供一个自定义的语音对象，其中包含一个 id，例如 { "id": "voice_1234" }
    pub voice: Value,
}
#[derive(Debug, Serialize, Clone)]
pub struct FileContentPart {
    /// base64 编码的文件数据，当作为字符串将文件传递给模型时使用
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_data: Option<String>,
    /// 已上传文件的 ID，用作输入
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// 文件名，当以字符串形式将文件传递给模型时使用
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
}
#[derive(Debug, Serialize, Clone)]
pub struct ContentObject {
    /// 内容块类型，决定哪一个内容字段有值
    pub r#type: String,

    /// [Self::type] == "text" 时传入
    ///
    /// 文本内容
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    /// [Self::type] == "image_url" 时传入
    ///
    /// 图片 url 或者 base64 编码的图片
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<ChatCompletionContentPartImage>,

    /// [Self::type] == "input_audio" 时传入
    ///
    /// 音频数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_audio: Option<ChatCompletionContentPartInputAudio>,

    /// [Self::type] == "file" 时传入
    ///
    /// 文件内容
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<FileContentPart>,

    /// [Self::type] == "refusal" 时传入
    /// 存在 role: "assistant" 中
    ///
    /// 模型生成的拒绝消息
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,

    /// 标记可复用提示前缀的结束位置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_breakpoint: Option<PromptCacheBreakpoint>,
}

/// 提示缓存断点
#[derive(Debug, Serialize, Clone)]
pub struct PromptCacheBreakpoint {
    /// 固定为 "explicit"
    pub mode: String,
    /// 断点的最短存活时间，取 "30m" 或 "12h"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(untagged)]
pub enum Content {
    /// 整段内容就是一个字符串
    Text(String),
    /// 内容是若干自带类型的内容块
    Objects(Vec<ContentObject>),
}

/// 提示缓存选项
#[derive(Debug, Serialize, Clone)]
pub struct PromptCacheOptions {
    /// 缓存断点的最短存活时间，取 "30m"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
    /// 隐式断点模式，取 "implicit" 或 "explicit"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// 已弃用的函数声明
#[derive(Debug, Serialize, Clone)]
pub struct ChatCompletionFunctions {
    /// 要调用的函数名称
    pub name: String,
    /// 函数描述
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 函数参数的 JSON schema
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
}

/// 模型可以调用的工具
#[derive(Debug, Serialize, Clone)]
#[serde(untagged)]
pub enum ChatCompletionTool {
    /// 函数工具
    Function(ToolCallRequest),
    /// 自定义工具
    Custom(CustomToolChatCompletions),
}

#[derive(Debug, Serialize, Clone)]
pub struct CustomToolChatCompletions {
    /// 固定为 "custom"
    pub r#type: String,
    /// 自定义工具的属性
    pub custom: CustomToolProperties,
}

#[derive(Debug, Serialize, Clone)]
pub struct CustomToolProperties {
    /// 自定义工具的名称，用于在工具调用中标识它
    pub name: String,
    /// 自定义工具的描述
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 自定义工具的输入格式，默认为无约束文本
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<Value>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct TokenUsage {
    /// 生成的 token 数
    pub completion_tokens: i32,
    /// 提示词消耗的 token 数
    pub prompt_tokens: i32,
    /// `prompt_tokens` 与 `completion_tokens` 之和
    pub total_tokens: i32,
    /// 生成 token 的细分
    pub completion_tokens_details: Option<CompletionTokensDetails>,
    /// 提示词 token 的细分
    pub prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct CompletionTokensDetails {
    /// 预测输出中被采纳的 token 数
    pub accepted_prediction_tokens: Option<i32>,
    /// 模型生成的音频 token 数
    pub audio_tokens: Option<i32>,
    /// 推理消耗的 token 数
    pub reasoning_tokens: Option<i32>,
    /// 生成的文本 token 数
    pub text_tokens: Option<i32>,
    /// 预测输出中未被采纳的 token 数
    pub rejected_prediction_tokens: Option<i32>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct PromptTokensDetails {
    /// 提示词中的音频 token 数
    pub audio_tokens: Option<i32>,
    /// 命中缓存的 token 数
    pub cached_tokens: Option<i32>,
    /// 提示词中的文本 token 数
    pub text_tokens: Option<i32>,
    /// 提示词中的图片 token 数
    pub image_tokens: Option<i32>,
    /// 写入缓存的 token 数
    pub cache_write_tokens: Option<i32>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ChatCompletionMessageParam {
    /// 消息具体内容
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Content>,
    /// 模型生成的推理消息
    /// - 非 OpenAI 标准参数
    /// - DeepSeek tool_calls 思维链
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,

    /// 消息作者的角色
    pub role: Role,

    /// 参与者的可选名称。为模型提供信息，以区分同一角色的不同参与者
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// role: "assistant"
    ///
    /// 格式
    /// ```json
    /// {id: String}
    /// ```
    /// 关于模型先前音频响应的数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<Value>,

    /// role: "assistant"
    ///
    /// 模型生成的工具调用。在函数调用中，需要将该消息放到消息上下文中
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ChatCompletionMessageToolCall>>,

    /// role: "tool"
    ///
    /// 用于标识工具调用的 id，此时 content 为本地函数调用的返回值，需要将该消息放到消息上下文中
    /// 模型将调用结果转换为自然语言输出
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,

    /// role: "assistant"
    ///
    /// 模型生成的拒答内容
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,

    /// role: "assistant"
    ///
    /// 已弃用的函数调用
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function_call: Option<Value>,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct ToolCallRequestParams {
    /// 要调用的函数名称
    pub name: String,

    /// 函数描述。模型根据此描述决定是否调用该函数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// 描述函数参数的 JSON schema 对象
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,

    /// 是否强制执行严格的参数验证
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// 发送给模型的工具调用参数
#[derive(Debug, Serialize, Clone)]
pub struct ToolCallRequest {
    /// 工具调用类型，固定值为 "function"
    pub r#type: String,

    /// 工具调用请求参数
    pub function: ToolCallRequestParams,
}

#[derive(Debug, Deserialize)]
pub struct ChatCompletion {
    /// 聊天补全的唯一标识符
    pub id: String,

    /// 聊天补全选项列表
    pub choices: Vec<ChatCompletionChoice>,

    /// 聊天补全创建时间的 Unix 时间戳（秒级）
    pub created: i64,

    /// 用于聊天补全的模型名称
    pub model: String,

    /// 对象类型，固定为 "chat.completion"
    pub object: String,

    /// 处理请求时使用的服务层级
    pub service_tier: Option<String>,

    /// 本次请求的键值对
    pub metadata: Option<Value>,

    /// 请求输入与生成输出的审核结果
    pub moderation: Option<Value>,

    /// 此指纹代表模型运行时的后端配置
    /// 可与 seed 请求参数结合使用，以判断后端变更是否可能影响确定性
    /// 注意：OpenAI 已弃用此字段
    pub system_fingerprint: Option<String>,

    /// 补全请求的用量统计信息
    pub usage: Option<TokenUsage>,
}

/// 实时流式传输聊天完成。使用服务器发送事件接收模型返回的完成片段
#[derive(Debug, Deserialize)]
pub struct ChatStreamCompletion {
    /// 聊天补全的唯一标识符
    pub id: String,

    /// 聊天补全选项列表
    pub choices: Vec<ChatStreamCompletionChoice>,

    /// 聊天补全创建时间的 Unix 时间戳（秒级）
    pub created: i64,

    /// 用于聊天补全的模型名称
    pub model: String,
    /// 对象类型，流式分片固定为 "chat.completion.chunk"
    pub object: String,
    /// 用于规整流式载荷长度的随机字符串
    pub obfuscation: Option<String>,
    /// 处理请求时使用的服务层级
    pub service_tier: Option<String>,

    /// 此指纹代表模型运行时的后端配置
    /// 可与 seed 请求参数结合使用，以判断后端变更是否可能影响确定性
    /// 注意：OpenAI 已弃用此字段
    pub system_fingerprint: Option<String>,

    /// 补全请求的用量统计信息
    pub usage: Option<TokenUsage>,

    /// 请求输入与生成输出的审核结果
    pub moderation: Option<Value>,
}

/// 对话消息
#[derive(Debug, Deserialize, Clone)]
pub struct ChatCompletionMessage {
    /// 消息内容
    pub content: Option<String>,
    /// 模型拒绝生成时的拒答内容
    pub refusal: Option<String>,
    /// 消息作者的角色
    pub role: Role,
    /// 模型可能返回的推理消息
    ///
    /// TODO: 非标准，OpenAI 无此字段
    pub reasoning_content: Option<String>,
    /// 消息的注释（如适用），例如在使用网络搜索工具时
    /// # JSON 结构
    /// ```json
    /// {
    ///     "type": "url_citation",
    ///     "url_citation": {
    ///         "end_index": number,
    ///         "start_index": number,
    ///         "title": "string",
    ///         "url": "string"
    ///     }
    /// }
    /// ```
    pub annotations: Option<Value>,
    /// 如果请求了音频输出模式，此对象包含模型音频响应的相关数据
    pub audio: Option<ChatCompletionMessageAudio>,
    /// 模型返回的工具调用参数
    pub tool_calls: Option<Vec<ChatCompletionMessageToolCall>>,
    /// 已弃用，改为使用 [Self::tool_calls]
    pub function_call: Option<Value>,
}

/// 流式完成中模型返回的增量片段
#[derive(Debug, Deserialize, Clone)]
pub struct ChatCompletionStreamResponseDelta {
    /// 音频增量片段
    pub audio: Option<ChatCompletionMessageAudio>,
    /// 片段内容
    pub content: Option<String>,
    /// 已弃用的函数调用片段
    pub function_call: Option<Value>,
    /// 工具调用片段
    pub tool_calls: Option<Vec<ChatCompletionMessageToolCallChunk>>,
    /// 消息作者的角色
    pub role: Option<Role>,
    /// 模型拒绝生成时的拒答内容
    pub refusal: Option<String>,
    /// 模型可能返回的推理消息
    ///
    /// TODO: 非标准，OpenAI 无此字段
    pub reasoning_content: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatCompletionMessageFunctionToolCallFunction {
    /// 模型选择的本地函数名称
    /// - 流式消息中，该字段可能分批次返回
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// 调用函数时使用的参数，由模型生成的 JSON 格式字符串
    /// 注意：模型生成的 JSON 不一定总是有效的，且可能产生函数模式中未定义的参数
    /// 在调用函数前，请务必在代码中验证这些参数
    /// 需要通过 JSON schema 进行验证
    /// - 流式消息中，该字段可能分批次返回
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}
impl Default for ChatCompletionMessageFunctionToolCallFunction {
    fn default() -> Self {
        ChatCompletionMessageFunctionToolCallFunction {
            name: Some(String::new()),
            arguments: Some(String::new()),
        }
    }
}

/// 模型生成的音频数据
#[derive(Debug, Deserialize, Clone)]
pub struct ChatCompletionMessageAudio {
    /// 唯一标识符
    pub id: Option<String>,
    /// 由模型生成的 Base64 编码音频字节，格式遵循请求中的规定
    pub data: Option<String>,
    /// 此音频响应在服务器上不再可用于多轮对话的 Unix 时间戳（以秒为单位）
    pub expires_at: Option<i32>,
    /// 模型生成的音频转录文本
    pub transcript: Option<String>,
}

/// 对模型创建的函数工具的一次调用
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatCompletionMessageFunctionToolCall {
    /// 工具调用的唯一标识符
    pub id: String,
    /// 模型调用的函数信息
    pub function: ChatCompletionMessageFunctionToolCallFunction,
    /// 工具调用类型，固定值为 "function"
    pub r#type: String,
}
/// 模型生成的工具调用
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum ChatCompletionMessageToolCall {
    Custom(ChatCompletionMessageCustomToolCall),
    Function(ChatCompletionMessageFunctionToolCall),
}
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatCompletionMessageCustomToolCallFunction {
    /// 模型生成的自定义工具调用的输入
    pub input: String,
    /// 要调用的自定义工具的名称
    pub name: String,
}

/// 对模型创建的自定义工具的调用
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatCompletionMessageCustomToolCall {
    /// 工具调用的唯一标识符
    pub id: String,
    /// 模型调用的函数信息
    pub custom: ChatCompletionMessageCustomToolCallFunction,
    /// 工具调用类型，固定值为 "custom"
    pub r#type: String,
}

/// 流式完成中的一个工具调用片段
#[derive(Debug, Deserialize, Clone)]
pub struct ChatCompletionMessageToolCallChunk {
    /// 该调用在 tool_calls 数组中的下标
    pub index: i32,
    /// 工具调用的唯一标识符
    pub id: Option<String>,
    /// 工具调用类型，固定值为 "function"
    pub r#type: Option<String>,
    /// 模型调用的函数信息
    pub function: Option<ChatCompletionMessageFunctionToolCallFunction>,
}

#[derive(Debug, Deserialize)]
pub struct ChatCompletionChoice {
    /// 模型停止生成的原因
    pub finish_reason: String,
    /// 该选项在 choices 中的下标
    pub index: i32,
    /// 这次补全产生的消息
    pub message: ChatCompletionMessage,
    /// # JSON 结构
    /// ```json
    /// {
    ///     "content": [
    ///         {
    ///             "token": "string",
    ///             "bytes": [number] | null,
    ///             "logprob": number,
    ///             "top_logprobs": [
    ///                 {
    ///                     "token": "string",
    ///                     "bytes": [number] | null,
    ///                     "logprob": number
    ///                 }
    ///             ]
    ///         }
    ///     ],
    ///     "refusal": [
    ///         {
    ///             "token": "string",
    ///             "bytes": [number] | null,
    ///             "logprob": number,
    ///             "top_logprobs": [
    ///                 {
    ///                     "token": "string",
    ///                     "bytes": [number] | null,
    ///                     "logprob": number
    ///                 }
    ///             ]
    ///         }
    ///     ]
    /// }
    /// ```
    pub logprobs: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct ChatStreamCompletionChoice {
    /// 由流式模型响应生成的聊天完成增量片段
    pub delta: ChatCompletionStreamResponseDelta,
    /// 模型停止生成的原因，流未结束时为 `None`
    pub finish_reason: Option<String>,
    /// 该选项在 choices 中的下标
    pub index: i32,
    /// 输出 token 的对数概率信息
    pub logprobs: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::ChatCompletion;

    #[test]
    fn a_chat_completion_body_parses() {
        // 纯数据描述，验收是一段真实响应体能解析
        let completion: ChatCompletion = serde_json::from_str(
            r#"{"id":"x","object":"chat.completion","created":1,"model":"m",
                "choices":[{"index":0,"message":{"role":"assistant","content":"hi"},
                            "finish_reason":"stop"}]}"#,
        )
        .expect("parse the chat completions body");
        assert_eq!(completion.choices.len(), 1);
    }
}
