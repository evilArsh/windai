//! 一次真实请求把 Tree 从入队推到静止
//!
//! ```bash
//! cargo test -p agent --test llm_flow -- --include-ignored --nocapture
//! ```
//!
//! 提供商参数取自仓库根目录的 .env, 事件直接打印到标准输出

use agent::handler::AgentHandle;
use agent::tree::NodeId;
use agent::tree::event::TreeEvent;
use ai::Message;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::timeout;

#[path = "common/lib.rs"]
mod common;

const TASK: &str = "用一句话回答: 2+2 等于几;
识别https://raw.giteeusercontent.com/pcio/windflow/raw/main/docs/preview.png中的内容.";
const FOLLOW_UP: &str = "再回答一次: 2+2 等于几";

/// 一次往返的最长等待时间
const FLOW_TIMEOUT: Duration = Duration::from_secs(180);

#[ignore = "need .env"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_llm_flow_test() {
    common::init();
    let handle = common::start(common::ds_llm_flow_router()).await;
    let mut events = handle.subscribe();
    let mut root = None;

    handle
        .append_prompt(None, common::system("回答必须使用简体中文"))
        .await
        .expect("append the system prompt of the first round");

    let first = timeout(FLOW_TIMEOUT, drive(&handle, &mut events, TASK, &mut root))
        .await
        .expect("the first round reaches quiescence before the timeout");
    assert!(!first.to_text().is_empty(), "the first round has an output");

    // 提示词插在日志末尾, 没有用户消息时保留到下一轮请求
    let node = root.expect("the root node is created");
    handle
        .append_prompt(Some(node), common::system("本轮回答必须以 [round2] 开头"))
        .await
        .expect("append the system prompt of the second round");
    handle
        .append_prompt(Some(node), common::user("补充信息: 4 是偶数"))
        .await
        .expect("append the user prompt of the second round");

    let second = timeout(
        FLOW_TIMEOUT,
        drive(&handle, &mut events, FOLLOW_UP, &mut root),
    )
    .await
    .expect("the second round reaches quiescence before the timeout");
    let text = second.to_text();
    assert!(
        text.contains("[round2]"),
        "the mid-history system prompt reaches the model: {text}"
    );
}

async fn drive(
    handle: &AgentHandle,
    events: &mut broadcast::Receiver<TreeEvent>,
    task: &str,
    root: &mut Option<NodeId>,
) -> Message {
    handle
        .enqueue(None, common::user(task))
        .await
        .expect("enqueue the user task");
    let mut output = None;
    loop {
        let event = events.recv().await.expect("receive an event");
        log::debug!("{event:?}");
        match event {
            TreeEvent::NodeCreated { node, parent: None } => *root = Some(node),
            TreeEvent::ApprovalRequested { node, call_id, .. } => {
                log::debug!("approve node {node} task {call_id}");
                handle
                    .approve(node, call_id)
                    .await
                    .expect("approve the tool call");
            }
            TreeEvent::Done { node, content } if Some(node) == *root => output = Some(content),
            TreeEvent::Sealed { .. } => break,
            _ => (),
        }
    }
    output.expect("the root node publishes its output")
}
