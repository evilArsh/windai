use ai::Content;
use serde_json::Value;

#[derive(Debug, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
}

#[derive(Debug)]
pub enum Step {
    Spawn(Spawn),
    Deny { call_id: String, reason: String },
}

impl Step {
    pub fn call_id(&self) -> &str {
        match self {
            Self::Spawn(spawn) => &spawn.call_id,
            Self::Deny { call_id, .. } => call_id,
        }
    }
}

#[derive(Debug)]
pub struct Spawn {
    pub call_id: String,
    pub tool: String,
    pub input: Input,
    pub detached: bool,
    pub fork: bool,
    pub suspended: bool,
}

#[derive(Debug)]
pub enum Input {
    /// 工具请求的业务参数
    Args(Value),
    Content(Vec<Content>),
}
