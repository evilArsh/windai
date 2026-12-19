//! One real LLM flow, writing every event as jsonl for observation
//!
//! Logs are written to `~/.windai_test`:
//!
//! - `<file>` records every event, including phase transitions and streaming deltas
//! - `<stem>.session.jsonl` is the agent session log, holding only persisted events
//!
//! Environment variables:
//!
//! - `WIND_TEST_TASK` first-round task
//! - `WIND_TEST_FOLLOW_UP` follow-up question
//! - `WIND_TEST_CLEAR` delete both log files of this run before starting, default false
//! - `WIND_TEST_AUTO_APPROVE` approve tool calls automatically, default true; when disabled the run stops at the first approval request
//! - `WIND_TEST_FILE` flow log file name, default flow.jsonl
//!
//! Logs are not deleted when the run ends
//!
//! Every combination of the two boolean switches:
//!
//! ```bash
//! # clear=false, auto_approve=true, file=flow.jsonl (default)
//! cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//!
//! # clear=false, auto_approve=false
//! WIND_TEST_AUTO_APPROVE=false cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//!
//! # clear=true, auto_approve=true
//! WIND_TEST_CLEAR=true cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//!
//! # clear=true, auto_approve=false
//! WIND_TEST_CLEAR=true WIND_TEST_AUTO_APPROVE=false cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//! ```
//!
//! File name switch:
//!
//! ```bash
//! # clear each time, write the run1 log pair
//! WIND_TEST_CLEAR=true WIND_TEST_FILE=run1.jsonl cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//!
//! # keep the existing logs and append
//! WIND_TEST_FILE=run1.jsonl cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//!
//! # keep the existing logs and stop at the approval request
//! WIND_TEST_AUTO_APPROVE=false WIND_TEST_FILE=approval.jsonl cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//! ```
//!
//! Task and follow-up switches:
//!
//! ```bash
//! # custom first-round task
//! WIND_TEST_TASK='用一句话解释 recursion' cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//!
//! # custom first-round task and follow-up
//! WIND_TEST_TASK='先回答 2+2, 再识别 https://example.com/a.png 并设置 fork=true' \
//! WIND_TEST_FOLLOW_UP='再回答一次 2+2' \
//! cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//! ```
//!
//! All switches at once:
//!
//! ```bash
//! WIND_TEST_CLEAR=true \
//! WIND_TEST_AUTO_APPROVE=false \
//! WIND_TEST_FILE=full-run.jsonl \
//! WIND_TEST_TASK='先回答 2+2, 再调用模型工具识别图片并设置 fork=true 和 approval=true' \
//! WIND_TEST_FOLLOW_UP='再回答一次 2+2' \
//! cargo test -p agent --test llm_jsonl -- --include-ignored --nocapture
//! ```

use agent::context::{Context, Kind, TurnId};
use agent::handler::{Agent, AgentHandle};
use agent::tree::{NodeId, Phase, is_busy};
use ai::Message;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::timeout;

#[path = "common/lib.rs"]
mod common;

const DEFAULT_TASK: &str = "\
请完成以下两件事:
1. 用一句话回答 2+2 等于几.
2. 调用模型工具识别 https://raw.giteeusercontent.com/pcio/windflow/raw/main/docs/preview.png 中的内容. \
所有tool call 都必须被审批 \
拿到识别结果后用一句话总结图片内容.";
const DEFAULT_FOLLOW_UP: &str = "再回答一次: 2+2 等于几";
const DEFAULT_FILE: &str = "flow.jsonl";

/// Longest wait for one round trip
const FLOW_TIMEOUT: Duration = Duration::from_secs(180);

struct Config {
    task: String,
    follow_up: String,
    clear: bool,
    auto_approve: bool,
    file: String,
}

impl Config {
    fn from_env() -> Self {
        Self {
            task: text("WIND_TEST_TASK", DEFAULT_TASK),
            follow_up: text("WIND_TEST_FOLLOW_UP", DEFAULT_FOLLOW_UP),
            clear: flag("WIND_TEST_CLEAR", false),
            auto_approve: flag("WIND_TEST_AUTO_APPROVE", true),
            file: text("WIND_TEST_FILE", DEFAULT_FILE),
        }
    }
}

/// Every event stream, for observing one flow
struct FlowLog {
    file: File,
    kinds: BTreeSet<String>,
    root_turns: Vec<TurnId>,
}

impl FlowLog {
    fn open(path: &Path) -> Self {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open the flow log");
        Self {
            file,
            kinds: BTreeSet::new(),
            root_turns: Vec::new(),
        }
    }

    fn append(&mut self, context: &Context) {
        let value = serde_json::to_value(context).expect("serialize the flow log entry");
        if let Some(kind) = value.get("kind").and_then(Value::as_str) {
            self.kinds.insert(kind.to_owned());
        }
        writeln!(self.file, "{value}").expect("write the flow log entry");
    }
}

#[ignore = "need .env"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_llm_jsonl_test() {
    common::init();
    let config = Config::from_env();
    let dir = home().join(".windai_test");
    let flow_path = dir.join(&config.file);
    let session = session_path(&dir, &config.file);
    prepare(&dir, config.clear, &flow_path, &session);
    let mut flow = FlowLog::open(&flow_path);
    println!("flow log: {}", flow_path.display());
    println!("session log: {}", session.display());

    let mut root = Agent::read_snapshot(&session)
        .iter()
        .find(|node| node.parent().is_none())
        .map(|node| node.id());
    let (handle, runner) = common::start(common::ds_llm_flow_router(), session.clone());
    let mut events = handle.subscribe();
    let mut outputs = BTreeMap::new();

    handle
        .append_prompt(None, common::system("回答必须使用简体中文"))
        .await
        .expect("append the system prompt of the first round");

    let first = timeout(
        FLOW_TIMEOUT,
        drive(
            &handle,
            &mut events,
            &mut flow,
            &config.task,
            config.auto_approve,
            &mut root,
            &mut outputs,
        ),
    )
    .await
    .expect("the first round reaches the root terminal phase before the timeout");
    let Some(first) = first else {
        println!("the flow stops at the approval request; rerun with WIND_TEST_AUTO_APPROVE=true");
        handle.shutdown();
        runner.await.expect("finish writing session records");
        return;
    };
    assert!(!first.to_text().is_empty(), "the first round has an output");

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
        drive(
            &handle,
            &mut events,
            &mut flow,
            &config.follow_up,
            config.auto_approve,
            &mut root,
            &mut outputs,
        ),
    )
    .await
    .expect("the second round reaches the root terminal phase before the timeout");
    let Some(second) = second else {
        println!("the flow stops at the approval request; rerun with WIND_TEST_AUTO_APPROVE=true");
        handle.shutdown();
        runner.await.expect("finish writing session records");
        return;
    };
    assert!(
        second.to_text().contains("[round2]"),
        "the mid-history system prompt reaches the model"
    );

    println!("observed kinds: {:?}", flow.kinds);
    for kind in ["prompt", "message", "phase"] {
        assert!(
            flow.kinds.contains(kind),
            "the flow log has no {kind} event; adjust WIND_TEST_TASK if the model did not comply"
        );
    }

    handle.shutdown();
    runner.await.expect("finish writing session records");
    let restored = Agent::read_snapshot(&session);
    let root = restored.iter().find(|n| n.id() == node).unwrap();
    assert_eq!(flow.root_turns.len(), 2);
    assert_ne!(flow.root_turns[0], flow.root_turns[1]);
    assert_eq!(root.turn_id(), &flow.root_turns[1]);
    assert_eq!(
        root.current_turn()[0].prompts(),
        common::user("补充信息: 4 是偶数").content
    );
    for id in &flow.root_turns {
        let turn = root.contexts().turn(id);
        assert!(turn.first().unwrap().message_data().unwrap().role.is_user());
        assert!(
            turn.last()
                .unwrap()
                .message_data()
                .unwrap()
                .role
                .is_assistant()
        );
    }
    assert!(!is_busy(&restored), "the restored session is quiescent");
    assert!(
        restored.iter().all(|node| node.phase() == Phase::Done),
        "every restored node is done"
    );
}

async fn drive(
    handle: &AgentHandle,
    events: &mut broadcast::Receiver<Context>,
    flow: &mut FlowLog,
    task: &str,
    auto_approve: bool,
    root: &mut Option<NodeId>,
    outputs: &mut BTreeMap<NodeId, Message>,
) -> Option<Message> {
    handle
        .enqueue(None, common::user(task), None)
        .await
        .expect("enqueue the user task");
    let mut turn = None;
    loop {
        let context = events.recv().await.expect("receive a flow event");
        flow.append(&context);
        if matches!(context.data, Kind::Spawn { parent: None, .. }) {
            *root = Some(context.node);
        }
        if Some(context.node) == *root {
            let id = turn.get_or_insert_with(|| {
                flow.root_turns.push(context.turn_id.clone());
                context.turn_id.clone()
            });
            assert_eq!(&context.turn_id, id);
            assert_eq!(context.by_turn, None);
        }
        match &context.data {
            Kind::Message { data, .. } if data.role.is_assistant() => {
                outputs.insert(context.node, data.clone());
            }
            Kind::Approve { call_id, .. } => {
                if auto_approve {
                    handle
                        .approve(context.node, call_id.clone())
                        .await
                        .expect("approve the tool call");
                } else {
                    println!(
                        "approval requested at node {}; auto approval is off",
                        context.node
                    );
                    return None;
                }
            }
            Kind::Phase { to } if to.is_terminal() && Some(context.node) == *root => {
                return outputs.remove(&context.node);
            }
            _ => (),
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .expect("locate the home directory")
}

fn session_path(dir: &Path, file: &str) -> PathBuf {
    let stem = Path::new(file)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("flow");
    dir.join(format!("{stem}.session.jsonl"))
}

fn prepare(dir: &Path, clear: bool, flow: &Path, session: &Path) {
    std::fs::create_dir_all(dir).expect("create the test directory");
    if !clear {
        return;
    }
    for path in [flow, session] {
        match std::fs::remove_file(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => panic!("remove {}: {error}", path.display()),
        }
    }
}

fn flag(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(value) => matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

fn text(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}
