//! ```bash
//! cargo test -p agent --test llm_flow -- --include-ignored --nocapture
//! ```

use agent::context::{Context, Kind};
use agent::handler::AgentHandle;
use agent::log::{Log, fold};
use agent::tree::{NodeId, Phase, Tree};
use ai::{Content, Message};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::timeout;

#[path = "common/lib.rs"]
mod common;

const TASK: &str = "用一句话回答: 2+2 等于几;
识别https://raw.giteeusercontent.com/pcio/windflow/raw/main/docs/preview.png中的内容.";
const FOLLOW_UP: &str = "再回答一次: 2+2 等于几";

/// Longest wait for one round trip
const FLOW_TIMEOUT: Duration = Duration::from_secs(180);

#[ignore = "need .env"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_llm_flow_test() {
    common::init();
    let dir = tempfile::tempdir().expect("session directory");
    let session = dir.path().join("session.jsonl");
    let (handle, runner) = common::start(common::ds_llm_flow_router(), session.clone());
    let mut events = handle.subscribe();
    let mut root = None;
    let mut outputs = BTreeMap::new();

    handle
        .append_prompt(None, common::system("回答必须使用简体中文"))
        .await
        .expect("append the system prompt of the first round");

    let first = timeout(
        FLOW_TIMEOUT,
        drive(&handle, &mut events, TASK, &mut root, &mut outputs),
    )
    .await
    .expect("the first round reaches quiescence before the timeout");
    assert!(!first.to_text().is_empty(), "the first round has an output");

    // the prompt is appended to the log and kept for the next request when there is no user message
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
        drive(&handle, &mut events, FOLLOW_UP, &mut root, &mut outputs),
    )
    .await
    .expect("the second round reaches quiescence before the timeout");
    let text = second.to_text();
    assert!(
        text.contains("[round2]"),
        "the mid-history system prompt reaches the model: {text}"
    );

    // the session file folds into a closed tree holding the tool result and the final answer
    handle.shutdown();
    runner.await.expect("finish writing session records");
    let restored = Tree::restore(fold(Log::read(&session)), broadcast::channel(16).0);
    assert!(restored.is_quiescent());
    assert_eq!(
        restored
            .nodes()
            .filter(|node| node.phase() != Phase::Done)
            .count(),
        0,
        "every node ends in a terminal phase"
    );
    let root = restored.node(node).expect("the root is recovered");
    let messages = root.contexts().messages();
    assert!(
        messages.iter().any(|message| message
            .content
            .iter()
            .any(|content| matches!(content, Content::ToolCallRes { .. }))),
        "the tool result survives the restart"
    );
    assert!(
        messages
            .last()
            .is_some_and(|message| message.clone().to_text().contains("[round2]")),
        "the last answer survives the restart"
    );
}

async fn drive(
    handle: &AgentHandle,
    events: &mut broadcast::Receiver<Context>,
    task: &str,
    root: &mut Option<NodeId>,
    outputs: &mut BTreeMap<NodeId, Message>,
) -> Message {
    handle
        .enqueue(None, common::user(task), None)
        .await
        .expect("enqueue the user task");
    loop {
        let context = events.recv().await.expect("receive a log entry");
        log::debug!("{context:?}");
        match &context.data {
            Kind::Spawn { parent: None, .. } => *root = Some(context.node),
            Kind::Message { data, .. } if data.role.is_assistant() => {
                outputs.insert(context.node, data.clone());
            }
            Kind::Approve { call_id, .. } => {
                log::debug!("approve node {} task {call_id}", context.node);
                handle
                    .approve(context.node, call_id.clone())
                    .await
                    .expect("approve the tool call");
            }
            Kind::Phase { to } if to.is_terminal() && Some(context.node) == *root => {
                return outputs
                    .remove(&context.node)
                    .expect("the root publishes its output");
            }
            _ => (),
        }
    }
}
