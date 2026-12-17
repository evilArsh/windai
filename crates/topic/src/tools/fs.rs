use async_stream::try_stream;
use encoding_rs::UTF_8;
use process_wrap::tokio::CommandWrap;
#[cfg(unix)]
use process_wrap::tokio::ProcessSession;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::timeout;
use tools::{Result, ToolChunk, ToolDelta, ToolError, ToolRequest, ToolStream, tool, tool_router};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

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

pub struct Fs(pub PathBuf);

fn absolute_path(path: &str) -> Result<PathBuf> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(ToolError::Denied("path must be absolute".into()));
    }
    Ok(path)
}

/// File and byte range to read
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// Absolute path to the input file
    path: String,
    /// Starting byte offset. Defaults to 0
    offset: Option<u64>,
    /// Byte limit, at least 1. Default and maximum are 1 MiB
    limit: Option<u64>,
}

#[derive(Serialize)]
struct ReadResult {
    path: String,
    size: u64,
    binary: bool,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
}

/// Destination file and text to write
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// Absolute path to the output file
    path: String,
    /// UTF-8 text to write
    data: String,
    /// Append to existing contents. Defaults to false (overwrite)
    #[serde(default)]
    append: bool,
}

#[derive(Serialize)]
struct WriteResult {
    path: String,
    bytes: usize,
}

fn default_true() -> bool {
    true
}

/// Directory and traversal limits
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScanArgs {
    /// Absolute path to the directory to scan
    path: String,
    /// Descend into subdirectories. Defaults to true
    #[serde(default = "default_true")]
    recursive: bool,
    /// Recursion depth, unlimited by default. Use 0 for direct children only
    max_depth: Option<u32>,
    /// Maximum entries to return, at least 1. Defaults to 2000
    #[schemars(range(min = 1))]
    limit: Option<usize>,
}

#[derive(Serialize)]
struct ScanResult {
    root: String,
    entries: Vec<ScanEntry>,
    truncated: bool,
}

#[derive(Serialize)]
struct ScanEntry {
    path: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
}

/// Program and execution settings
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecArgs {
    /// Executable name or path without arguments or shell syntax
    #[schemars(length(min = 1))]
    command: String,
    /// Arguments in order, one string each. Defaults to an empty list
    #[serde(default)]
    args: Vec<String>,
    /// Override the topic's working directory for this process
    cwd: Option<String>,
    /// Environment variables to add or override
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Positive timeout in milliseconds. Defaults to 30000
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

#[tool_router(host, source = "fs")]
impl Fs {
    #[tool(description = "Read a file's size and text, omitting binary content.")]
    async fn read(&self, args: ReadArgs) -> Result<ReadResult> {
        let path = absolute_path(&args.path)?;
        blocking(move || read_blocking(path, args)).await
    }

    #[tool(description = "Write text to a file and create missing parent directories.")]
    async fn write(&self, args: WriteArgs) -> Result<WriteResult> {
        let path = absolute_path(&args.path)?;
        blocking(move || write_blocking(path, args)).await
    }

    #[tool(description = "List directory entries without following symbolic links.")]
    async fn scan(&self, args: ScanArgs) -> Result<ScanResult> {
        let limit = match args.limit {
            Some(0) => return Err(ToolError::Denied("limit must be positive".into())),
            Some(limit) => limit,
            None => SCAN_LIMIT,
        };
        let root = absolute_path(&args.path)?;
        blocking(move || scan_blocking(root, args, limit)).await
    }

    #[tool(
        stream,
        description = "Run a non-interactive program without a shell and stream stdout and stderr.",
        timeout = exec_timeout
    )]
    fn exec(&self, mut args: ExecArgs) -> ToolStream<'_> {
        Box::pin(try_stream! {
            args.cwd.get_or_insert_with(|| self.0.to_string_lossy().into_owned());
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

fn read_blocking(path: PathBuf, args: ReadArgs) -> Result<ReadResult> {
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
    let truncated = offset.saturating_add(buffer.len() as u64) < size;
    let content = if buffer.contains(&0) {
        None
    } else {
        String::from_utf8(buffer).ok()
    };
    Ok(ReadResult {
        path: args.path,
        size,
        binary: content.is_none(),
        truncated,
        content,
    })
}

fn write_blocking(path: PathBuf, args: WriteArgs) -> Result<WriteResult> {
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
    Ok(WriteResult {
        path: args.path,
        bytes,
    })
}

struct Scan {
    entries: Vec<ScanEntry>,
    limit: usize,
    truncated: bool,
}

impl Scan {
    fn push(&mut self, path: &Path, root: &Path, kind: &'static str, size: Option<u64>) -> bool {
        if self.entries.len() >= self.limit {
            self.truncated = true;
            return false;
        }
        let relative = path.strip_prefix(root).unwrap_or(path);
        self.entries.push(ScanEntry {
            path: relative.to_string_lossy().into_owned(),
            kind,
            size,
        });
        true
    }
}

fn scan_blocking(root: PathBuf, args: ScanArgs, limit: usize) -> Result<ScanResult> {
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
    Ok(ScanResult {
        root: args.path,
        entries: scan.entries,
        truncated: scan.truncated,
    })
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
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut command = CommandWrap::from(command);
    #[cfg(unix)]
    command.wrap(ProcessSession);
    let mut child = command
        .spawn()
        .map_err(|error| ToolError::Denied(format!("cannot start {}: {error}", args.command)))?;
    let stdout = Arc::new(Mutex::new(Capture::default()));
    let stderr = Arc::new(Mutex::new(Capture::default()));
    let mut pipes = JoinSet::new();
    if let Some(pipe) = child.stdout().take() {
        pipes.spawn(read_pipe(pipe, stdout.clone(), tx.clone(), Capture::stdout));
    }
    if let Some(pipe) = child.stderr().take() {
        pipes.spawn(read_pipe(pipe, stderr.clone(), tx, Capture::stderr));
    }

    let (status, timed_out) = match timeout(Duration::from_millis(ms), child.wait()).await {
        Ok(status) => (
            status.map_err(|error| {
                ToolError::Denied(format!("cannot wait for the child: {error}"))
            })?,
            false,
        ),
        Err(_) => {
            let _ = child.start_kill();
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
    let stdout = stdout.lock().unwrap_or_else(|error| error.into_inner());
    let mut result = json!({
        "code": status.code(),
        "timed_out": timed_out,
        "truncated": incomplete || stdout.truncated,
        "stdout": stdout.text,
    });
    if timed_out || !status.success() {
        let stderr = stderr.lock().unwrap_or_else(|error| error.into_inner());
        let (diagnostics, truncated) = stderr.diagnostics();
        result["stderr"] = json!(diagnostics);
        if truncated {
            result["truncated"] = Value::Bool(true);
        }
    }
    Ok(result)
}

#[derive(Default)]
struct Capture {
    text: String,
    truncated: bool,
}

impl Capture {
    fn stdout(&mut self, text: String) -> ToolDelta {
        if !self.truncated {
            let room = OUTPUT_LIMIT - self.text.len();
            self.text.push_str(&text[..text.floor_char_boundary(room)]);
            self.truncated = text.len() > room;
        }
        ToolDelta::Stdout { text }
    }

    fn stderr(&mut self, text: String) -> ToolDelta {
        self.text.push_str(&text);
        if self.text.len() > OUTPUT_LIMIT {
            let start = self.text.ceil_char_boundary(self.text.len() - OUTPUT_LIMIT);
            self.text.drain(..start);
            self.truncated = true;
        }
        ToolDelta::Stderr { text }
    }

    fn diagnostics(&self) -> (&str, bool) {
        // A bare CR rewrites the line, including across pipe reads
        for (index, _) in self.text.rmatch_indices('\r') {
            let line = &self.text[index..];
            if !line.starts_with("\r\n") {
                return (line.split_once('\n').map_or("", |(_, tail)| tail), false);
            }
        }
        (&self.text, self.truncated)
    }
}

async fn read_pipe(
    mut pipe: impl AsyncRead + Unpin,
    capture: Arc<Mutex<Capture>>,
    tx: mpsc::Sender<ToolDelta>,
    delta: fn(&mut Capture, String) -> ToolDelta,
) -> Result<()> {
    let mut decoder = UTF_8.new_decoder_without_bom_handling();
    let mut buffer = [0u8; 8192];
    loop {
        let n = pipe
            .read(&mut buffer)
            .await
            .map_err(|e| ToolError::Internal(format!("cannot read process output: {e}")))?;
        let chunk = &buffer[..n];
        let mut text =
            String::with_capacity(decoder.max_utf8_buffer_length(n).unwrap_or(3 * (n + 4)));
        let _ = decoder.decode_to_string(chunk, &mut text, n == 0);
        if !text.is_empty() {
            let delta = delta(
                &mut capture.lock().unwrap_or_else(|error| error.into_inner()),
                text,
            );
            // Only live updates are dropped when the queue fills
            let _ = tx.try_send(delta);
        }
        if n == 0 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Capture, Fs, OUTPUT_LIMIT, ReadArgs, read_pipe};
    use futures::StreamExt;
    use serde_json::{Value, json};
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use std::{env, fs};
    use tempfile::tempdir;
    use tokio::sync::mpsc;
    use tokio::time::{Instant, timeout};
    use tools::{CallCtx, ToolChunk, ToolDelta, ToolHost, ToolRequest, ToolStream};

    fn call<'a>(host: &'a Fs, name: &str, arguments: Value) -> ToolStream<'a> {
        let request = ToolRequest {
            source: "_builtin".into(),
            server_name: "fs".into(),
            tool_name: name.into(),
            arguments,
        };
        let ctx = CallCtx {
            extensions: Default::default(),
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
        read_pipe(input.as_bytes(), Default::default(), tx, Capture::stdout)
            .await
            .expect("read");
        let mut result = String::new();
        while let Some(ToolDelta::Stdout { text }) = rx.recv().await {
            result.push_str(&text);
        }
        assert_eq!(result, input);
    }

    #[tokio::test]
    async fn progress_only_reaches_the_live_stream() {
        let input = format!("starting\n{}\nfailure\ndetails", "\rworking".repeat(8192));
        let capture = Arc::new(Mutex::new(Capture::default()));
        let (tx, mut rx) = mpsc::channel(32);
        read_pipe(input.as_bytes(), capture.clone(), tx, Capture::stderr)
            .await
            .unwrap();
        let mut live = String::new();
        while let Some(ToolDelta::Stderr { text }) = rx.recv().await {
            live.push_str(&text);
        }
        assert_eq!(live, input);
        assert_eq!(
            capture.lock().unwrap().diagnostics(),
            ("failure\ndetails", false)
        );
    }

    #[test]
    fn diagnostics_keep_the_end_of_stderr_and_preserve_crlf_across_reads() {
        let mut capture = Capture::default();
        capture.stderr("before\r".into());
        capture.stderr("\nwarning".into());
        assert_eq!(capture.diagnostics(), ("before\r\nwarning", false));
        capture.stderr("你".repeat(OUTPUT_LIMIT));
        capture.stderr("\nfinal error".into());
        let (error, truncated) = capture.diagnostics();
        assert!(truncated && error.len() <= OUTPUT_LIMIT);
        assert!(error.ends_with("\nfinal error"));
        capture.stderr("\rworking".into());
        assert_eq!(capture.diagnostics(), ("", false));

        let mut stdout = Capture::default();
        stdout.stdout("before\rafter\r\n".into());
        assert_eq!(stdout.text, "before\rafter\r\n");
        stdout.stdout("你".repeat(OUTPUT_LIMIT));
        assert!(stdout.truncated && stdout.text.len() <= OUTPUT_LIMIT);
        assert!(stdout.text.ends_with('你'));
    }

    #[tokio::test]
    async fn routed_reads_serialize_the_direct_result_without_binary_content() {
        let dir = tempdir().expect("dir");
        let path = dir.path().join("binary");
        fs::write(&path, b"a\0b").expect("write");
        let host = Fs(env::current_dir().unwrap());
        let result = host
            .read(ReadArgs {
                path: path.to_string_lossy().into_owned(),
                offset: None,
                limit: None,
            })
            .await
            .expect("read");
        assert!(result.binary);
        assert!(result.content.is_none());
        let routed = finish(call(&host, "read", json!({"path":path}))).await;
        assert_eq!(routed, serde_json::to_value(result).expect("serialize"));
        assert!(routed.get("content").is_none());
    }

    #[tokio::test]
    async fn requires_absolute_paths_and_scans_all_directories() {
        let dir = tempdir().expect("dir");
        let host = Fs(env::current_dir().unwrap());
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

    fn script(unix: &str, windows: &str) -> Value {
        if cfg!(windows) {
            json!({"command":"powershell.exe","args":["-NoProfile","-NonInteractive","-Command",windows]})
        } else {
            json!({"command":"/bin/sh","args":["-c",unix]})
        }
    }

    #[tokio::test]
    async fn exec_only_requires_a_program_and_does_not_inherit_the_terminal() {
        let host = Fs(env::current_dir().unwrap());
        let actual = finish(call(&host, "exec", json!({"command":"whoami"}))).await;
        assert_eq!(actual["code"], 0);
        assert!(!actual["stdout"].as_str().unwrap().trim().is_empty());
        for params in [
            json!({}),
            json!({"command":""}),
            json!({"command":"pwd","args":true}),
        ] {
            assert!(call(&host, "exec", params).next().await.unwrap().is_err());
        }
        let args = script(
            "if ( : </dev/tty ) 2>/dev/null || read -r line; then exit 1; fi",
            "if (-not [Console]::IsInputRedirected) {exit 1}",
        );
        let result = finish(call(&host, "exec", args)).await;
        assert_eq!(result["code"], 0);
    }

    #[tokio::test]
    async fn exec_uses_optional_cwd_and_streams_before_exit() {
        let dir = tempdir().expect("dir");
        let host = Fs(env::current_dir().unwrap());
        let actual = finish(call(&host, "exec", script("pwd", "(Get-Location).Path"))).await;
        assert_eq!(
            Path::new(actual["stdout"].as_str().expect("directory").trim())
                .canonicalize()
                .unwrap(),
            env::current_dir().unwrap().canonicalize().unwrap()
        );
        let mut args = script(
            r#"printf 'tick\r' >&2; while [ ! -e release ]; do sleep 0.02; done; pwd"#,
            r#"[Console]::Error.Write('tick' + [char]13); while (!(Test-Path release)) {Start-Sleep -Milliseconds 20}; (Get-Location).Path"#,
        );
        args["cwd"] = json!(dir.path());
        args["timeout_ms"] = json!(10_000);
        let mut stream = call(&host, "exec", args);
        let first = timeout(Duration::from_secs(5), stream.next())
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
        assert!(result.get("stderr").is_none());
        assert_eq!(
            Path::new(result["stdout"].as_str().expect("stdout").trim())
                .canonicalize()
                .unwrap(),
            dir.path().canonicalize().expect("cwd")
        );
    }

    #[tokio::test]
    async fn exec_returns_diagnostics_only_on_failure() {
        let host = Fs(env::current_dir().unwrap());
        let args = script(
            "printf '%0100000d' 0 >&2; printf result",
            "[Console]::Error.Write('0' * 100000); [Console]::Write('result')",
        );
        let result = finish(call(&host, "exec", args)).await;
        assert_eq!(result["stdout"], "result");
        assert_eq!(result["truncated"], false);
        assert!(result.get("stderr").is_none());

        let args = script(
            r#"printf 'partial'; printf 'status\rprogress\nerror\ndetails' >&2; exit 2"#,
            r#"[Console]::Write('partial'); [Console]::Error.Write("status`rprogress`nerror`ndetails"); exit 2"#,
        );
        let result = finish(call(&host, "exec", args)).await;
        assert_eq!(result["code"], 2);
        assert_eq!(result["stdout"], "partial");
        assert_eq!(result["stderr"], "error\ndetails");
    }

    #[tokio::test]
    async fn exec_times_out_and_drains_past_the_capture_limit() {
        let host = Fs(env::current_dir().unwrap());
        let mut args = script("sleep 5", "Start-Sleep -Seconds 5");
        args["timeout_ms"] = json!(30);
        let result = finish(call(&host, "exec", args)).await;
        assert_eq!(result["timed_out"], true);
        let result = finish(call(
            &host,
            "exec",
            script("printf '%0100000d' 0", "[Console]::Write('0' * 100000)"),
        ))
        .await;
        assert_eq!(result["truncated"], true);
        assert_eq!(
            result["stdout"].as_str().expect("stdout").len(),
            OUTPUT_LIMIT
        );
    }
}
