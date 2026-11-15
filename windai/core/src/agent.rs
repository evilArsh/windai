pub mod events;
pub mod handler;
mod jobs;
pub(crate) mod tree;
use crate::error::Result;
use crate::llm::domain::{LlmFailure, LlmOutcome, LlmSpec, Suspended, WaitAnswer};
pub use tree::phase::{CancelOrigin, Phase};

use self::tree::{JobId, NodeId};
use tokio_util::sync::CancellationToken;

/// 系统 tool_call 预留关键字
///
/// TODO: 设想 new feature：
/// mod系统通过实现这些关键工具使 agent 拥有核心功能。
/// 系统拥有默认的实现以保证基础功能运转
pub const SPAWN_AGENT_NAME: &str = "wind_spawn_agent";

pub struct Delivery {
    pub node: NodeId,
    pub spec: LlmSpec,
}

/// 输入的任务
#[derive(Debug)]
pub enum Input {
    Fresh(LlmSpec),
    Children,
    External(WaitAnswer),
    /// 节点空闲时一次取走的全部待消费输入
    Idle(Vec<LlmSpec>),
}

#[derive(Debug)]
pub struct SpawnRequest {
    pub id: NodeId,
    pub spec: LlmSpec,
    pub detached: bool,
}

#[derive(Debug)]
pub enum Outcome {
    Completed(LlmOutcome),
    Failed(LlmFailure),
    Suspend(Suspended),
    Spawn { spawn: Vec<SpawnRequest> },
}

pub struct Ctx {
    // 节点id(instance id)
    pub node: NodeId,
    pub job: JobId,
    pub cancel: CancellationToken,
}

impl Ctx {
    pub fn new(node: NodeId, job: JobId, cancel: CancellationToken) -> Self {
        Self { node, job, cancel }
    }
}

#[async_trait::async_trait]
pub trait Runner: Send + Sync + 'static {
    async fn run(&self, ctx: Ctx, input: Input) -> Outcome;
}

#[async_trait::async_trait]
pub trait Deliver: Send + Sync {
    async fn deliver(&self, child: NodeId, parent: NodeId) -> Result<Option<Delivery>>;
}
