use agent::tools::{Result, ToolChunk, ToolDelta, ToolError, ToolRequest, ToolStream, tool_host};
use async_stream::try_stream;
use encoding_rs::UTF_8;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::timeout;

/// Maximum bytes per read
const READ_LIMIT_MAX: u64 = 1024 * 1024;

/// Maximum bytes retained per output stream
const OUTPUT_LIMIT: usize = 32 * 1024;

/// Time allowed for pipes to drain after the child exits
const PIPE_GRACE: Duration = Duration::from_millis(500);

/// Default process timeout in milliseconds
const EXEC_TIMEOUT: u64 = 30_000;

/// Default entry limit per directory scan
const SCAN_LIMIT: usize = 2000;

pub struct Fs;

fn absolute_path(path: &str) -> Result<PathBuf> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(ToolError::Denied("path must be absolute".into()));
    }
    Ok(path)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// Absolute path of the file to read.
    path: String,
    /// Byte offset to start reading from. Defaults to 0.
    offset: Option<u64>,
    /// Maximum number of bytes to read. Defaults to 1 MiB; larger values are capped.
    limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// Absolute path of the file to write.
    path: String,
    /// Text to write.
    data: String,
    /// Append to the file instead of replacing it. Defaults to false.
    #[serde(default)]
    append: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScanArgs {
    /// Absolute path of the directory to scan.
    path: String,
    /// Whether to scan subdirectories. Defaults to true.
    #[serde(default = "default_true")]
    recursive: bool,
    /// Maximum depth of subdirectories to list. 0 lists direct children only.
    max_depth: Option<u32>,
    /// Maximum number of entries to return. Must be positive; defaults to 2000.
    #[schemars(range(min = 1))]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecArgs {
    /// Program to run.
    command: String,
    /// Command-line arguments.
    #[serde(default)]
    args: Vec<String>,
    /// Optional working directory. If omitted, inherits the host process directory.
    cwd: Option<String>,
    /// Environment variables to add or override.
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Timeout in milliseconds. Must be positive; defaults to 30000.
    #[schemars(range(min = 1))]
    timeout_ms: Option<u64>,
}

async fn blocking<T, F>(task: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    spawn_blocking(task)
        .await
        .map_err(|error| ToolError::Internal(format!("blocking task failed: {error}")))?
}

fn io_error(path: &Path, error: std::io::Error) -> ToolError {
    ToolError::Denied(format!("{}: {error}", path.display()))
}

#[tool_host(source = "fs")]
impl Fs {
    /// Read a file. Returns the file size and the requested text slice; binary content is not returned.
    #[tool]
    async fn read(&self, args: ReadArgs) -> Result<Value> {
        let path = absolute_path(&args.path)?;
        blocking(move || read_blocking(path, args)).await
    }

    /// Write text to a file, creating parent directories as needed.
    #[tool]
    async fn write(&self, args: WriteArgs) -> Result<Value> {
        let path = absolute_path(&args.path)?;
        blocking(move || write_blocking(path, args)).await
    }

    /// List a directory tree.
    #[tool]
    async fn scan(&self, args: ScanArgs) -> Result<Value> {
        let limit = match args.limit {
            Some(0) => return Err(ToolError::Denied("limit must be positive".into())),
            Some(limit) => limit,
            None => SCAN_LIMIT,
        };
        let root = absolute_path(&args.path)?;
        blocking(move || scan_blocking(root, args, limit)).await
    }

    /// Run a program directly without a shell and stream stdout and stderr.
    #[tool(timeout = exec_timeout)]
    fn exec(&self, args: ExecArgs) -> ToolStream<'_> {
        Box::pin(try_stream! {
            let (tx, mut rx) = mpsc::channel(16);
            let mut run = pin!(exec(args, tx));
            let result = loop {
                tokio::select! {
                    result = &mut run => break result,
                    Some(delta) = rx.recv() => yield ToolChunk::Delta(delta),
                }
            };
            while let Ok(delta) = rx.try_recv() {
                yield ToolChunk::Delta(delta);
            }
            yield ToolChunk::Finish(result?);
        })
    }
}

/// Tool timeout = process timeout + pipe drain grace period + 1 s for cleanup
fn exec_timeout(request: &ToolRequest) -> Duration {
    let ms = request
        .arguments
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(EXEC_TIMEOUT);
    Duration::from_millis(ms) + PIPE_GRACE + Duration::from_secs(1)
}

fn read_blocking(path: PathBuf, args: ReadArgs) -> Result<Value> {
    let limit = match args.limit {
        Some(0) => return Err(ToolError::Denied("limit must be positive".into())),
        Some(limit) => limit.min(READ_LIMIT_MAX),
        None => READ_LIMIT_MAX,
    };
    let meta = std::fs::metadata(&path).map_err(|error| io_error(&path, error))?;
    if meta.is_dir() {
        return Err(ToolError::Denied(format!(
            "{} is a directory",
            path.display()
        )));
    }
    let size = meta.len();
    let offset = args.offset.unwrap_or(0).min(size);
    let mut file = std::fs::File::open(&path).map_err(|error| io_error(&path, error))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| io_error(&path, error))?;
    let mut buffer = Vec::new();
    file.take(limit)
        .read_to_end(&mut buffer)
        .map_err(|error| io_error(&path, error))?;
    let binary = buffer.contains(&0) || std::str::from_utf8(&buffer).is_err();
    let truncated = offset.saturating_add(buffer.len() as u64) < size;
    let mut result = json!({
        "path": path.display().to_string(),
        "size": size,
        "binary": binary,
        "truncated": truncated,
    });
    if !binary && let Ok(content) = String::from_utf8(buffer) {
        result["content"] = Value::String(content);
    }
    Ok(result)
}

fn write_blocking(path: PathBuf, args: WriteArgs) -> Result<Value> {
    if path.is_dir() {
        return Err(ToolError::Denied(format!(
            "{} is a directory",
            path.display()
        )));
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    let bytes = args.data.len();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(args.append)
        .truncate(!args.append)
        .open(&path)
        .map_err(|error| io_error(&path, error))?;
    file.write_all(args.data.as_bytes())
        .map_err(|error| io_error(&path, error))?;
    Ok(json!({ "path": path.display().to_string(), "bytes": bytes }))
}

struct Scan {
    entries: Vec<Value>,
    limit: usize,
    truncated: bool,
}

impl Scan {
    fn push(&mut self, path: &Path, root: &Path, kind: &str, size: Option<u64>) -> bool {
        if self.entries.len() >= self.limit {
            self.truncated = true;
            return false;
        }
        let relative = path.strip_prefix(root).unwrap_or(path);
        let mut entry = json!({
            "path": relative.to_string_lossy(),
            "kind": kind,
        });
        if let Some(size) = size {
            entry["size"] = Value::from(size);
        }
        self.entries.push(entry);
        true
    }
}

fn scan_blocking(root: PathBuf, args: ScanArgs, limit: usize) -> Result<Value> {
    if !root.is_dir() {
        return Err(ToolError::Denied(format!(
            "{} is not a directory",
            root.display()
        )));
    }
    let mut scan = Scan {
        entries: Vec::new(),
        limit,
        truncated: false,
    };
    walk(
        &root,
        &root,
        0,
        args.recursive,
        args.max_depth.unwrap_or(u32::MAX),
        &mut scan,
    )?;
    Ok(json!({
        "root": root.display().to_string(),
        "entries": scan.entries,
        "truncated": scan.truncated,
    }))
}

fn walk(
    root: &Path,
    dir: &Path,
    depth: u32,
    recursive: bool,
    max_depth: u32,
    scan: &mut Scan,
) -> Result<()> {
    let mut items: Vec<(PathBuf, std::fs::FileType)> = std::fs::read_dir(dir)
        .map_err(|error| io_error(dir, error))?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| Some((entry.path(), entry.file_type().ok()?)))
        .collect();
    items.sort_by(|left, right| left.0.cmp(&right.0));
    for (path, kind) in items {
        if kind.is_symlink() {
            if !scan.push(&path, root, "symlink", None) {
                return Ok(());
            }
        } else if kind.is_dir() {
            if !scan.push(&path, root, "dir", None) {
                return Ok(());
            }
            if recursive && depth < max_depth {
                walk(root, &path, depth + 1, recursive, max_depth, scan)?;
            }
        } else {
            let size = std::fs::metadata(&path)
                .map_err(|error| io_error(&path, error))?
                .len();
            if !scan.push(&path, root, "file", Some(size)) {
                return Ok(());
            }
        }
    }
    Ok(())
}

async fn exec(args: ExecArgs, tx: mpsc::Sender<ToolDelta>) -> Result<Value> {
    let ms = args.timeout_ms.unwrap_or(EXEC_TIMEOUT);
    if ms == 0 {
        return Err(ToolError::Denied("timeout_ms must be positive".into()));
    }
    let mut command = Command::new(&args.command);
    if let Some(cwd) = args.cwd {
        command.current_dir(cwd);
    }
    command
        .args(&args.args)
        .envs(&args.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| ToolError::Denied(format!("cannot start {}: {error}", args.command)))?;
    let stdout = Capture::default();
    let stderr = Capture::default();
    let mut pipes = JoinSet::new();
    if let Some(pipe) = child.stdout.take() {
        pipes.spawn(read_pipe(pipe, stdout.clone(), tx.clone(), |text| {
            ToolDelta::Stdout { text }
        }));
    }
    if let Some(pipe) = child.stderr.take() {
        pipes.spawn(read_pipe(pipe, stderr.clone(), tx, |text| {
            ToolDelta::Stderr { text }
        }));
    }

    let (status, timed_out) = match timeout(Duration::from_millis(ms), child.wait()).await {
        Ok(status) => (
            status.map_err(|error| {
                ToolError::Denied(format!("cannot wait for the child: {error}"))
            })?,
            false,
        ),
        Err(_) => {
            let _ = child.kill().await;
            (
                child.wait().await.map_err(|error| {
                    ToolError::Denied(format!("cannot reap the child: {error}"))
                })?,
                true,
            )
        }
    };

    let drained = timeout(PIPE_GRACE, async {
        while let Some(result) = pipes.join_next().await {
            result
                .map_err(|error| ToolError::Internal(format!("output task failed: {error}")))??;
        }
        Ok::<_, ToolError>(())
    })
    .await;
    let incomplete = match drained {
        Ok(result) => {
            result?;
            false
        }
        Err(_) => true,
    };
    Ok(json!({
        "code": status.code(),
        "timed_out": timed_out,
        "truncated": incomplete || stdout.truncated() || stderr.truncated(),
        "stdout": stdout.text(),
        "stderr": stderr.text(),
    }))
}

#[derive(Clone, Default)]
struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    truncated: Arc<AtomicBool>,
}

impl Capture {
    fn append(&self, chunk: &[u8]) {
        let mut bytes = self.bytes.lock().unwrap_or_else(|error| error.into_inner());
        let room = OUTPUT_LIMIT.saturating_sub(bytes.len());
        if chunk.len() > room {
            self.truncated.store(true, Ordering::Relaxed);
        }
        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }

    fn text(&self) -> String {
        let bytes = self.bytes.lock().unwrap_or_else(|error| error.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn truncated(&self) -> bool {
        self.truncated.load(Ordering::Relaxed)
    }
}

async fn read_pipe(
    mut pipe: impl AsyncRead + Unpin,
    capture: Capture,
    tx: mpsc::Sender<ToolDelta>,
    delta: fn(String) -> ToolDelta,
) -> Result<()> {
    let mut decoder = UTF_8.new_decoder_without_bom_handling();
    let mut buffer = [0u8; 8192];
    loop {
        let n = pipe
            .read(&mut buffer)
            .await
            .map_err(|e| ToolError::Internal(format!("cannot read process output: {e}")))?;
        let chunk = &buffer[..n];
        capture.append(chunk);
        let mut text =
            String::with_capacity(decoder.max_utf8_buffer_length(n).unwrap_or(3 * (n + 4)));
        let _ = decoder.decode_to_string(chunk, &mut text, n == 0);
        if !text.is_empty() {
            // Only live updates are dropped when the queue fills
            let _ = tx.try_send(delta(text));
        }
        if n == 0 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Capture, Fs, OUTPUT_LIMIT, read_pipe};
    use agent::tools::{CallCtx, ToolChunk, ToolDelta, ToolHost, ToolRequest, ToolStream};
    use futures::StreamExt;
    use serde_json::{Value, json};
    use std::time::Duration;
    use std::{env, fs};
    use tempfile::tempdir;
    use tokio::sync::mpsc;
    use tokio::time::{Instant, timeout};

    fn call<'a>(host: &'a Fs, name: &str, arguments: Value) -> ToolStream<'a> {
        let request = ToolRequest {
            source: "_builtin".into(),
            server_name: "fs".into(),
            tool_name: name.into(),
            arguments,
        };
        let ctx = CallCtx {
            contexts: None,
            node: 1,
            call_id: "call".into(),
            cancel: Default::default(),
            deadline: Instant::now() + host.timeout(&request),
        };
        host.call(request, ctx)
    }

    async fn finish(mut stream: ToolStream<'_>) -> Value {
        while let Some(chunk) = stream.next().await {
            if let ToolChunk::Finish(value) = chunk.expect("tool") {
                assert!(stream.next().await.is_none());
                return value;
            }
        }
        panic!("missing result")
    }

    #[tokio::test]
    async fn pipe_preserves_a_split_utf8_character() {
        let mut input = "x".repeat(8191);
        input.push('你');
        let (tx, mut rx) = mpsc::channel(2);
        read_pipe(input.as_bytes(), Capture::default(), tx, |text| {
            ToolDelta::Stdout { text }
        })
        .await
        .expect("read");
        let mut result = String::new();
        while let Some(ToolDelta::Stdout { text }) = rx.recv().await {
            result.push_str(&text);
        }
        assert_eq!(result, input);
    }

    #[tokio::test]
    async fn requires_absolute_paths_and_scans_all_directories() {
        let dir = tempdir().expect("dir");
        let host = Fs;
        for name in [".hidden", "target", "node_modules"] {
            fs::create_dir(dir.path().join(name)).expect("mkdir");
        }
        let scan = finish(call(&host, "scan", json!({"path":dir.path()}))).await;
        assert_eq!(scan["entries"].as_array().expect("entries").len(), 3);
        for (name, args) in [
            ("read", json!({"path":"x"})),
            ("write", json!({"path":"x","data":"y"})),
            ("scan", json!({"path":"."})),
        ] {
            let error = call(&host, name, args)
                .next()
                .await
                .expect("chunk")
                .expect_err("relative");
            assert!(error.to_string().contains("absolute"));
        }
        let path = dir.path().join(".hidden/new");
        finish(call(&host, "write", json!({"path":path,"data":"y"}))).await;
        assert_eq!(
            finish(call(&host, "read", json!({"path":path}))).await["content"],
            "y"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exec_uses_optional_cwd_and_streams_before_exit() {
        let dir = tempdir().expect("dir");
        let host = Fs;
        let actual = finish(call(&host, "exec", json!({"command":"/bin/pwd"}))).await;
        assert_eq!(
            actual["stdout"].as_str().expect("directory").trim(),
            env::current_dir().expect("cwd").to_string_lossy()
        );
        let mut stream = call(
            &host,
            "exec",
            json!({"command":"/bin/sh","cwd":dir.path(),"args":["-c","printf 'tick\\r' >&2; while [ ! -e release ]; do sleep 0.02; done; pwd"],"timeout_ms":4000}),
        );
        let first = timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("live output")
            .expect("chunk")
            .expect("stderr");
        fs::write(dir.path().join("release"), "").expect("release");
        assert_eq!(
            first,
            ToolChunk::Delta(ToolDelta::Stderr {
                text: "tick\r".into()
            })
        );
        let result = finish(stream).await;
        assert_eq!(result["timed_out"], false);
        assert_eq!(
            result["stdout"].as_str().expect("stdout").trim(),
            dir.path().canonicalize().expect("cwd").to_string_lossy()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exec_times_out_and_drains_past_the_capture_limit() {
        let host = Fs;
        let result = finish(call(
            &host,
            "exec",
            json!({"command":"/bin/sleep","args":["5"],"timeout_ms":30}),
        ))
        .await;
        assert_eq!(result["timed_out"], true);
        let result = finish(call(
            &host,
            "exec",
            json!({"command":"/bin/sh","args":["-c","printf '%0100000d' 0"]}),
        ))
        .await;
        assert_eq!(result["truncated"], true);
        assert_eq!(
            result["stdout"].as_str().expect("stdout").len(),
            OUTPUT_LIMIT
        );
    }
}
