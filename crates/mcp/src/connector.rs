use crate::McpOptions;
use crate::error::{McpError, Result};
use crate::runner::LaunchPlan;
use crate::{McpConfig, McpDefinition};
use process_wrap::tokio::CommandWrap;
#[cfg(unix)]
use process_wrap::tokio::ProcessGroup;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ProtocolVersion, SubscriptionFilter,
    Tool,
};
use rmcp::service::{
    ClientLifecycleMode, ClientServiceExt, DynService, NotificationContext, Peer, RunningService,
    RunningServiceCancellationToken,
};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransport;
use rmcp::transport::{IntoTransport, TokioChildProcess};
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::process::{ChildStderr, Command};
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

type Client = RunningService<RoleClient, Box<dyn DynService<RoleClient>>>;

fn payload_of(result: CallToolResult) -> std::result::Result<Value, serde_json::Error> {
    match result.structured_content {
        Some(value) => Ok(value),
        None => serde_json::to_value(result.content),
    }
}

/// stderr 单行保留的字节数
const STDERR_LINE_LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

impl From<Tool> for ToolDescriptor {
    fn from(tool: Tool) -> Self {
        Self {
            name: tool.name.into_owned(),
            description: tool.description.map(|description| description.into_owned()),
            input_schema: Value::Object((*tool.input_schema).clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallOutcome {
    Ok(Value),
    Failed(String),
}

pub struct Connection {
    peer: Peer<RoleClient>,
    service: Mutex<Option<(RunningServiceCancellationToken, JoinHandle<()>)>>,
    pub(crate) disconnected: CancellationToken,
    pub(crate) changed: Arc<Notify>,
    closed: AtomicBool,
    inflight: AtomicUsize,
    idle: Notify,
    /// 进程组 id，0 表示没有子进程
    #[cfg(unix)]
    pgid: AtomicU32,
    #[cfg(unix)]
    group_killed: AtomicBool,
}

pub(crate) struct Inflight(Arc<Connection>);

impl Inflight {
    pub(crate) async fn call(
        self,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
        deadline: Instant,
    ) -> CallOutcome {
        let Value::Object(arguments) = arguments else {
            return CallOutcome::Failed("the tool arguments must be a json object".to_owned());
        };
        let params = CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments);
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return CallOutcome::Failed("the call was cancelled".to_owned()),
            result = tokio::time::timeout_at(deadline, self.0.peer.call_tool_once(params)) => result,
        };
        let response = match response {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => return CallOutcome::Failed(error.to_string()),
            Err(_) => return CallOutcome::Failed("the operation timed out".to_owned()),
        };
        match response {
            CallToolResponse::Complete(result) => match payload_of(result) {
                Ok(value) => CallOutcome::Ok(value),
                Err(error) => {
                    CallOutcome::Failed(format!("cannot serialize the tool result: {error}"))
                }
            },
            _ => CallOutcome::Failed("the server returned an unsupported tool response".to_owned()),
        }
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        if self.0.inflight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

impl Connection {
    pub fn ready(&self) -> bool {
        !self.closed.load(Ordering::SeqCst) && !self.peer.is_transport_closed()
    }

    pub async fn open(
        definition: &McpDefinition,
        plan: &LaunchPlan,
        options: &McpOptions,
    ) -> Result<Arc<Connection>> {
        match &definition.config {
            McpConfig::Stdio { env, .. } => {
                let command = command(plan, env);
                let (transport, stderr) = TokioChildProcess::builder(command)
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|error| McpError::Connect(error.to_string()))?;
                #[cfg(unix)]
                let pgid = transport.id();
                if let Some(stderr) = stderr {
                    let name = definition.name.clone();
                    drain_stderr(stderr, move |line| log::debug!("[mcp] {name}: {line}"));
                }
                let connection = handshake(transport, options).await?;
                #[cfg(unix)]
                if let Some(pgid) = pgid {
                    connection.pgid.store(pgid, Ordering::SeqCst);
                }
                Ok(connection)
            }
            McpConfig::StreamableHttp { url } => {
                let transport = StreamableHttpClientTransport::from_uri(url.as_str());
                handshake(transport, options).await
            }
        }
    }

    pub async fn attach<R, W>(reader: R, writer: W, options: &McpOptions) -> Result<Arc<Connection>>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        handshake((reader, writer), options).await
    }

    pub async fn list_tools(
        &self,
        cancel: CancellationToken,
        deadline: Instant,
    ) -> Result<Vec<ToolDescriptor>> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::ShuttingDown);
        }
        let listed = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(McpError::Cancelled),
            result = tokio::time::timeout_at(deadline, self.peer.list_all_tools()) => result,
        };
        match listed {
            Ok(Ok(tools)) => Ok(tools.into_iter().map(ToolDescriptor::from).collect()),
            Ok(Err(error)) => Err(McpError::Service(error.to_string())),
            Err(_) => Err(McpError::Timeout),
        }
    }

    pub(crate) fn enter(self: &Arc<Self>) -> Inflight {
        self.inflight.fetch_add(1, Ordering::SeqCst);
        Inflight(self.clone())
    }

    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.wait_idle().await;
        let mut service = self.service.lock().await;
        let Some((cancel, task)) = service.take() else {
            #[cfg(unix)]
            self.kill_group();
            return;
        };
        cancel.cancel();
        if let Err(error) = task.await {
            log::warn!("cannot close the mcp connection: {error}");
        }
        #[cfg(unix)]
        self.kill_group();
    }

    #[cfg(unix)]
    fn kill_group(&self) {
        let pgid = self.pgid.load(Ordering::SeqCst);
        if pgid == 0 || self.group_killed.swap(true, Ordering::SeqCst) {
            return;
        }
        // SAFETY: kill 只接收整数进程组 id，不涉及指针
        unsafe {
            libc::kill(-(pgid as i32), libc::SIGKILL);
        }
    }

    async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inflight.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    fn new(client: Client, changed: Arc<Notify>) -> Self {
        let peer = client.peer().clone();
        let cancel = client.cancellation_token();
        let disconnected = CancellationToken::new();
        let ended = disconnected.clone().drop_guard();
        let listener = peer.clone();
        let signal = changed.clone();
        let task = tokio::spawn(async move {
            let _ended = ended;
            let listen = async move {
                let filter = SubscriptionFilter::builder().tools_list_changed().build();
                if let Ok(mut subscription) = listener.listen(filter).await {
                    while let Ok(Some(_)) = subscription.next().await {
                        signal.notify_one();
                    }
                }
            };
            let waiting = client.waiting();
            tokio::pin!(waiting);
            tokio::select! {
                _ = &mut waiting => (),
                () = listen => { let _ = waiting.await; }
            }
        });
        Self {
            peer,
            service: Mutex::new(Some((cancel, task))),
            disconnected,
            changed,
            closed: AtomicBool::new(false),
            inflight: AtomicUsize::new(0),
            idle: Notify::new(),
            #[cfg(unix)]
            pgid: AtomicU32::new(0),
            #[cfg(unix)]
            group_killed: AtomicBool::new(false),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some((cancel, _)) = self.service.get_mut().take() {
            cancel.cancel();
        }
        #[cfg(unix)]
        self.kill_group();
    }
}

struct Notifications(Arc<Notify>);

impl ClientHandler for Notifications {
    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.0.notify_one();
    }
}

async fn handshake<T, E, A>(transport: T, options: &McpOptions) -> Result<Arc<Connection>>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let changed = Arc::new(Notify::new());
    let started = tokio::time::timeout(
        options.connect_timeout,
        Notifications(changed.clone())
            .into_dyn()
            .serve_with_lifecycle(transport, lifecycle()),
    );
    match started.await {
        Ok(Ok(client)) => Ok(Arc::new(Connection::new(client, changed))),
        Ok(Err(error)) => Err(McpError::Connect(error.to_string())),
        Err(_) => Err(McpError::Timeout),
    }
}

/// 优先协商最新协议，对旧服务端回退到 initialize
fn lifecycle() -> ClientLifecycleMode {
    ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::LATEST],
        legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
    }
}

fn command(plan: &LaunchPlan, env: &BTreeMap<String, String>) -> CommandWrap {
    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .current_dir(&plan.cwd)
        // TODO: 沙箱化后恢复环境隔离
        // .env_clear()
        .kill_on_drop(true);
    for (key, value) in env {
        command.env(key, value);
    }
    #[cfg(unix)]
    {
        let mut wrapped = CommandWrap::from(command);
        wrapped.wrap(ProcessGroup::leader());
        wrapped
    }
    #[cfg(not(unix))]
    {
        CommandWrap::from(command)
    }
}

fn drain_stderr<F>(stderr: ChildStderr, log: F)
where
    F: Fn(&str) + Send + 'static,
{
    tokio::spawn(drain_reader(stderr, log));
}

/// 单行最多保留 STDERR_LINE_LIMIT 字节，超出部分丢弃
async fn drain_reader<R, F>(reader: R, log: F)
where
    R: AsyncRead + Unpin,
    F: Fn(&str),
{
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut truncated = false;
    loop {
        let available = match reader.fill_buf().await {
            Ok(available) => available,
            Err(error) => {
                log::warn!("cannot read the server stderr: {error}");
                return;
            }
        };
        if available.is_empty() {
            break;
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let (chunk, consumed) = match newline {
            Some(index) => (&available[..index], index + 1),
            None => (available, available.len()),
        };
        if !truncated {
            let room = STDERR_LINE_LIMIT - line.len();
            let take = chunk.len().min(room);
            line.extend_from_slice(&chunk[..take]);
            truncated = take < chunk.len();
        }
        reader.consume(consumed);
        if newline.is_some() {
            if line.ends_with(b"\r") {
                line.pop();
            }
            log(&String::from_utf8_lossy(&line));
            line.clear();
            truncated = false;
        }
    }
    if !line.is_empty() || truncated {
        log(&String::from_utf8_lossy(&line));
    }
}

#[cfg(test)]
mod tests {
    use super::{CallOutcome, STDERR_LINE_LIMIT, ToolDescriptor, drain_reader, payload_of};
    use crate::builtin;
    use rmcp::model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Tool,
    };
    use rmcp::service::{RequestContext, RoleServer};
    use rmcp::{ErrorData, ServerHandler};
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Instant, timeout};

    struct Echo;

    impl ServerHandler for Echo {
        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            Ok(CallToolResult::structured(json!({"ok":true})).into())
        }
    }

    #[tokio::test]
    async fn a_call_admitted_before_close_can_finish_on_the_original_connection() {
        let (connection, task) = builtin::connect(Echo, &Default::default())
            .await
            .expect("builtin");
        let permit = connection.enter();
        let closing = connection.close();
        tokio::pin!(closing);
        tokio::select! {
            biased;
            () = &mut closing => panic!("connection closed with an admitted call"),
            () = tokio::task::yield_now() => (),
        }
        assert!(!connection.ready());
        let reply = permit
            .call(
                "echo",
                json!({}),
                Default::default(),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        assert_eq!(reply, CallOutcome::Ok(json!({"ok":true})));
        timeout(Duration::from_secs(5), closing)
            .await
            .expect("drained");
        task.abort();
    }

    #[test]
    fn tool_descriptor_keeps_the_schema() {
        let tool = Tool::new(
            "echo",
            "returns the arguments",
            json!({"type": "object"}).as_object().unwrap().clone(),
        );
        let descriptor = ToolDescriptor::from(tool);
        assert_eq!(descriptor.name, "echo");
        assert_eq!(
            descriptor.description.as_deref(),
            Some("returns the arguments")
        );
        assert_eq!(descriptor.input_schema, json!({"type": "object"}));
    }

    #[test]
    fn a_structured_result_becomes_the_payload() {
        let result = CallToolResult::structured(json!({"a": 1}));
        assert_eq!(payload_of(result).unwrap(), json!({"a": 1}));
    }

    #[test]
    fn a_text_result_becomes_the_content_blocks() {
        let result = CallToolResult::success(vec![ContentBlock::text("done")]);
        assert_eq!(
            payload_of(result).unwrap(),
            json!([{"type": "text", "text": "done"}])
        );
    }

    #[tokio::test]
    async fn stderr_reader_keeps_lines_after_invalid_utf8() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let log = move |line: &str| {
            sink.lock()
                .expect("lock the captured lines")
                .push(line.to_owned());
        };
        let task = tokio::spawn(drain_reader(reader, log));
        writer
            .write_all(b"ok\n\xFFbad\n")
            .await
            .expect("write the stderr bytes");
        drop(writer);
        task.await.expect("the stderr reader must finish");
        let captured = captured.lock().expect("lock the captured lines");
        assert_eq!(captured.as_slice(), ["ok", "\u{FFFD}bad"]);
    }

    #[tokio::test]
    async fn stderr_reader_caps_a_long_line() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let log = move |line: &str| {
            sink.lock()
                .expect("lock the captured lines")
                .push(line.to_owned());
        };
        let task = tokio::spawn(drain_reader(reader, log));
        let mut payload = vec![b'x'; 100 * 1024];
        payload.extend_from_slice(b"\nok\n");
        writer
            .write_all(&payload)
            .await
            .expect("write the stderr bytes");
        drop(writer);
        task.await.expect("the stderr reader must finish");
        let captured = captured.lock().expect("lock the captured lines");
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].len(), STDERR_LINE_LIMIT);
        assert_eq!(captured[1], "ok");
    }
}
