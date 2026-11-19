use crate::block::Message;
use crate::tree::{JobId, NodeId};
use tokio_util::sync::CancellationToken;

pub mod block;
pub mod error;
pub mod handler;
pub mod router;
pub mod tree;

mod jobs;

// todo: 任务骨架: stream_task once_task poll_task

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
