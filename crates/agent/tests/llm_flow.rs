//! 一次真实请求把 Tree 从入队推到静止
//!
//! ```bash
//! cargo test -p wind-agent --test llm_flow -- --include-ignored --nocapture
//! ```
//!
//! 提供商参数取自仓库根目录的 .env, 事件直接打印到标准输出

use std::time::Duration;
use tokio::time::timeout;
use wind_agent::tree::event::TreeEvent;

#[path = "common/lib.rs"]
mod common;

const TASK: &str = "用一句话回答: 2+2 等于几;
识别https://raw.giteeusercontent.com/pcio/windflow/raw/main/docs/preview.png中的内容.";
// const TASK: &str = "查看本机操作系统信息";

/// 一次往返的最长等待时间
const FLOW_TIMEOUT: Duration = Duration::from_secs(180);

#[ignore = "need .env"]
#[tokio::test(flavor = "multi_thread", worker_threads = 5)]
async fn a_real_llm_flow_test() {
    common::init();
    let handle = common::start(common::ds_llm_flow_router()).await;
    let mut events = handle.subscribe();

    handle
        .enqueue(None, common::user(TASK))
        .await
        .expect("enqueue the user task");

    timeout(FLOW_TIMEOUT, async {
        loop {
            let event = events.recv().await.expect("receive an event");
            log::debug!("{event:?}");
            match event {
                TreeEvent::ApprovalRequested { node, task_id, .. } => {
                    log::debug!("approve node {node} task {task_id}");
                    handle
                        .approve(node, task_id)
                        .await
                        .expect("approve the tool call");
                }
                TreeEvent::Sealed { .. } => break,
                _ => (),
            }
        }
    })
    .await
    .expect("the flow reaches quiescence before the timeout");
}
