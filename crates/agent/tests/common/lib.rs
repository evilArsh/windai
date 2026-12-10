use agent::handler::{Agent, AgentHandle, AgentOptions};
use agent::router::Router;
use agent::tools::ModelTool;
use ai::{AdapterType, Content, Message, Model, Role};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::str::FromStr;
use tokio_util::sync::CancellationToken;

pub fn init() {
    dotenvy::dotenv().expect("仓库根目录的 .env 必须可读");
    let _ = env_logger::builder()
        .parse_env(env_logger::Env::default().default_filter_or("info"))
        .filter_module("llm_flow", log::LevelFilter::Debug)
        .try_init();
}

pub fn ds_llm_flow_router() -> Router {
    let mut router = Router::new();
    router
        .model(ModelTool {
            name: "deepseek-chat".into(),
            description: "DeepSeek LLM capability, support 1m contexts".into(),
            model: Model {
                name: env("TEST_MODEL"),
                description: "the chat model under test".into(),
                adapter: adapter("TEST_ADAPTER"),
                base_url: env("TEST_BASE_URL"),
                api_key: env("TEST_KEY"),
                endpoint: Some(env("TEST_ENDPOINT")),
                config: Some(config(json!({
                    "stream": env("TEST_STREAM") == "true",
                    "reasoning": {"effort": "high"},
                    // "tools": [
                    //     {"type": "deepseek_web_search", "name": "deepseek_web_search"},
                    //     {"type": "deepseek_read_url", "name": "deepseek_read_url"}
                    // ],
                }))),
                // {"reasoning": {"effort": "none/low/high/max"}}
                rule_str: None,
            },
        })
        .expect("register the chat model")
        .model(ModelTool {
            name: "deepseek-ocr".into(),
            description: "DeepSeek OCR capability, support image, pdf, microsoft word, excel"
                .into(),
            model: Model {
                name: env("TEST_OCR_MODEL"),
                description: "the ocr model under test".into(),
                adapter: adapter("TEST_OCR_ADAPTER"),
                base_url: env("TEST_OCR_BASE_URL"),
                api_key: env("TEST_OCR_KEY"),
                endpoint: Some(env("TEST_OCR_ENDPOINT")),
                config: None,
                rule_str: None,
            },
        })
        .expect("register the ocr model");
    router
}

/// Agent wired to the real router
pub fn start(router: Router, session: PathBuf) -> (AgentHandle, tokio::task::JoinHandle<()>) {
    let (agent, handle) = Agent::new(AgentOptions {
        router,
        cancel: CancellationToken::new(),
        session,
    });
    (handle, tokio::spawn(agent.run()))
}

/// One user message
pub fn user(text: &str) -> Message {
    Message::new(Role::User, vec![Content::new_text(text)])
}

/// One system message
pub fn system(text: &str) -> Message {
    Message::new(Role::System, vec![Content::new_text(text)])
}

fn adapter(key: &str) -> AdapterType {
    match AdapterType::from_str(env(key).to_ascii_lowercase().as_str()) {
        Ok(adapter) => adapter,
        Err(other) => panic!("{key} 不是可用适配器: {other}"),
    }
}

/// Model config: a json object turned into a Map
fn config(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(config) => config,
        other => panic!("模型配置必须是 json 对象: {other}"),
    }
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!(".env 缺少 {key}"))
}
