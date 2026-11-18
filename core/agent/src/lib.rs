use crate::block::Message;
use crate::tree::{JobId, NodeId};
use tokio_util::sync::CancellationToken;
use wind_ai::{ChatAdapter, Message as AiMessage, Model, Tools};

pub mod block;
pub mod error;
pub mod handler;
pub mod router;
pub mod tree;

mod jobs;

/// 系统 tool_call 预留关键字
///
/// TODO: 设想 new feature：
/// mod系统通过实现这些关键工具使 agent 拥有核心功能。
/// 系统拥有默认的实现以保证基础功能运转
pub const TOOL_SPAWN_AGENT: &str = "wind_spawn_agent";

// #[derive(Debug)]
// pub enum Outcome {
//     Completed(Message),
//     Failed(String),
//     /// TODO: 输出suspend的关键信息
//     Suspend,
//     /// TODO: 输出spawn请求的信息
//     Spawn,
// }

// /// 输入的任务
// #[derive(Debug)]
// pub enum Input {
//     /// 新建任务
//     Fresh(Vec<Content>),
//     /// 子任务结果
//     Children(Vec<Content>),
// }
