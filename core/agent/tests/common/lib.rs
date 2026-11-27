use serde_json::{Map, Value, json};
use std::str::FromStr;
use tokio_util::sync::CancellationToken;
use wind_agent::handler::{Agent, AgentHandle, AgentOptions};
use wind_agent::router::{Route, RouteSource, Router};
use wind_ai::{AdapterType, Content, Message, Model, Role};

pub fn init() {
    dotenvy::dotenv().expect("仓库根目录的 .env 必须可读");
    let _ = env_logger::builder()
        .parse_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();
}

pub fn ds_llm_flow_route() -> Vec<Route> {
    vec![
        Route {
            description: "DeepSeek LLM capability".to_string(),
            mode: true,
            fork: true,
            ..Route::capability(
                "deepseek-chat",
                Model {
                    name: env("TEST_MODEL"),
                    adapter: adapter("TEST_ADAPTER"),
                    base_url: env("TEST_BASE_URL"),
                    api_key: env("TEST_KEY"),
                    endpoint: Some(env("TEST_ENDPOINT")),
                    config: Some(config(json!({"stream":env("TEST_STREAM") == "true"}))),
                    rule_str: None,
                },
            )
        },
        Route {
            description: "DeepSeek OCR capability".to_string(),
            ..Route::capability(
                "deepseek-ocr",
                Model {
                    name: env("TEST_OCR_MODEL"),
                    adapter: adapter("TEST_OCR_ADAPTER"),
                    base_url: env("TEST_OCR_BASE_URL"),
                    api_key: env("TEST_OCR_KEY"),
                    endpoint: Some(env("TEST_OCR_ENDPOINT")),
                    config: None,
                    rule_str: None,
                },
            )
        },
    ]
}

/// 挂上真实路由的 Agent
pub async fn start(route: Vec<Route>) -> AgentHandle {
    let mut router = Router::new("deepseek-chat");
    router
        .replace(RouteSource::Host, route)
        .expect("register the routes");
    Agent::start(AgentOptions {
        router,
        cancel: CancellationToken::new(),
    })
}

/// 一条用户消息
pub fn user(text: &str) -> Message {
    Message::new(Role::User, vec![Content::new_text(text)])
}

fn adapter(key: &str) -> AdapterType {
    match AdapterType::from_str(env(key).to_ascii_lowercase().as_str()) {
        Ok(adapter) => adapter,
        Err(other) => panic!("{key} 不是可用适配器: {other}"),
    }
}

/// 模型配置: json 对象转成 Map
fn config(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(config) => config,
        other => panic!("模型配置必须是 json 对象: {other}"),
    }
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!(".env 缺少 {key}"))
}
