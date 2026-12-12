use super::descriptor;
use agent::error::{CoreError, Result};
use agent::tools::{CallCtx, Tool, ToolHost};
use async_trait::async_trait;
use schemars::schema_for;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::{JoinHandle, spawn_blocking};

/// 读取字节上限
const READ_LIMIT_MAX: u64 = 1024 * 1024;

/// 单路输出保留的字节上限
const OUTPUT_LIMIT: usize = 32 * 1024;

/// 子进程退出后等待管道关闭的宽限
const PIPE_GRACE: Duration = Duration::from_millis(500);

/// 默认的子进程超时
const EXEC_TIMEOUT: u64 = 30_000;

/// 目录扫描的默认条目上限
const SCAN_LIMIT: usize = 2000;

/// 扫描时跳过的目录名
const IGNORED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    "vendor",
    "coverage",
    "out",
    "venv",
];

/// 允许扫描的隐藏目录
const ALLOWED_HIDDEN_DIRS: &[&str] = &[".skills", ".agents"];

/// topic 内建的文件工具宿主
///
/// 四个工具共用一个结构体：它们共享同一个工作目录，拆开只会让注册表和测试多出三份
/// 相同的路径解析。
#[derive(Clone)]
pub struct Fs {
    workspace: PathBuf,
    tools: Vec<Tool>,
}

impl Fs {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            tools: vec![
                descriptor(
                    "fs",
                    READ,
                    "Read a file. Returns the file size and the requested text slice; binary content is not returned.",
                    schema_for!(ReadArgs),
                ),
                descriptor(
                    "fs",
                    WRITE,
                    "Write text to a file, creating parent directories as needed.",
                    schema_for!(WriteArgs),
                ),
                descriptor(
                    "fs",
                    SCAN,
                    "List a directory tree, skipping hidden and dependency directories.",
                    schema_for!(ScanArgs),
                ),
                descriptor(
                    "fs",
                    EXEC,
                    "Run a program directly, without a shell, and capture its output.",
                    schema_for!(ExecArgs),
                ),
            ],
        }
    }

    /// 相对路径按工作目录解析，绝对路径原样使用
    fn resolve(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace.join(path)
        }
    }
}

const READ: &str = "read";
const WRITE: &str = "write";
const SCAN: &str = "scan";
const EXEC: &str = "exec";

#[async_trait]
impl ToolHost for Fs {
    fn source(&self) -> &str {
        "fs"
    }

    fn list_tools(&self) -> Vec<Tool> {
        self.tools.clone()
    }

    async fn call(
        &self,
        source: &str,
        server_name: &str,
        name: &str,
        arguments: Value,
        _ctx: CallCtx,
    ) -> Result<Value> {
        if !self
            .tools
            .iter()
            .any(|tool| tool.matches(source, server_name, name))
        {
            return Err(CoreError::Denied(format!("unknown tool: {name}")));
        }
        match name {
            READ => self.read(arguments).await,
            WRITE => self.write(arguments).await,
            SCAN => self.scan(arguments).await,
            EXEC => self.exec(arguments).await,
            _ => Err(CoreError::Denied(format!("unknown tool: {name}"))),
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// Path of the file to read, relative to the workspace unless absolute.
    path: String,
    /// Byte offset to start reading from. Defaults to 0.
    offset: Option<u64>,
    /// Maximum number of bytes to read. Defaults to 1 MiB; larger values are capped.
    limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// Path of the file to write, relative to the workspace unless absolute.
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
    /// Directory to scan, relative to the workspace unless absolute.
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
    /// Working directory. Defaults to the workspace.
    cwd: Option<String>,
    /// Environment variables to add or override.
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Timeout in milliseconds. Must be positive; defaults to 30000.
    #[schemars(range(min = 1))]
    timeout_ms: Option<u64>,
}

fn parse<T: for<'de> Deserialize<'de>>(arguments: Value) -> Result<T> {
    serde_json::from_value(arguments)
        .map_err(|error| CoreError::Denied(format!("invalid tool arguments: {error}")))
}

async fn blocking<T, F>(task: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    spawn_blocking(task)
        .await
        .map_err(|error| CoreError::Internal(format!("blocking task failed: {error}")))?
}

fn io_error(path: &Path, error: std::io::Error) -> CoreError {
    CoreError::Denied(format!("{}: {error}", path.display()))
}

impl Fs {
    async fn read(&self, arguments: Value) -> Result<Value> {
        let args: ReadArgs = parse(arguments)?;
        let path = self.resolve(&args.path);
        blocking(move || read_blocking(path, args)).await
    }

    async fn write(&self, arguments: Value) -> Result<Value> {
        let args: WriteArgs = parse(arguments)?;
        let path = self.resolve(&args.path);
        blocking(move || write_blocking(path, args)).await
    }

    async fn scan(&self, arguments: Value) -> Result<Value> {
        let args: ScanArgs = parse(arguments)?;
        let limit = match args.limit {
            Some(0) => return Err(CoreError::Denied("limit must be positive".into())),
            Some(limit) => limit,
            None => SCAN_LIMIT,
        };
        let root = self.resolve(&args.path);
        blocking(move || scan_blocking(root, args, limit)).await
    }

    async fn exec(&self, arguments: Value) -> Result<Value> {
        let args: ExecArgs = parse(arguments)?;
        let timeout = match args.timeout_ms {
            Some(0) => return Err(CoreError::Denied("timeout_ms must be positive".into())),
            Some(value) => value,
            None => EXEC_TIMEOUT,
        };
        let cwd = match &args.cwd {
            Some(cwd) => self.resolve(cwd),
            None => self.workspace.clone(),
        };
        if !cwd.is_dir() {
            return Err(CoreError::Denied(format!(
                "cwd is not a directory: {}",
                cwd.display()
            )));
        }
        exec(args, cwd, timeout).await
    }
}

fn read_blocking(path: PathBuf, args: ReadArgs) -> Result<Value> {
    let limit = match args.limit {
        Some(0) => return Err(CoreError::Denied("limit must be positive".into())),
        Some(limit) => limit.min(READ_LIMIT_MAX),
        None => READ_LIMIT_MAX,
    };
    let meta = std::fs::metadata(&path).map_err(|error| io_error(&path, error))?;
    if meta.is_dir() {
        return Err(CoreError::Denied(format!(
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
        return Err(CoreError::Denied(format!(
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
        return Err(CoreError::Denied(format!(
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
        if kind.is_dir()
            && path
                .file_name()
                .is_some_and(|name| is_ignored_dir(&name.to_string_lossy()))
        {
            continue;
        }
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

fn is_ignored_dir(name: &str) -> bool {
    if name.starts_with('.') {
        return !ALLOWED_HIDDEN_DIRS.contains(&name);
    }
    IGNORED_DIRS.contains(&name)
}

async fn exec(args: ExecArgs, cwd: PathBuf, timeout: u64) -> Result<Value> {
    let mut command = tokio::process::Command::new(&args.command);
    command
        .args(&args.args)
        .current_dir(&cwd)
        .envs(&args.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| CoreError::Denied(format!("cannot start {}: {error}", args.command)))?;
    let stdout = Capture::default();
    let stderr = Capture::default();
    let mut pipes = Pipes(Vec::new());
    if let Some(pipe) = child.stdout.take() {
        pipes.0.push(spawn_pipe(pipe, stdout.clone()));
    }
    if let Some(pipe) = child.stderr.take() {
        pipes.0.push(spawn_pipe(pipe, stderr.clone()));
    }

    let (status, timed_out) =
        match tokio::time::timeout(Duration::from_millis(timeout), child.wait()).await {
            Ok(status) => (
                status.map_err(|error| {
                    CoreError::Denied(format!("cannot wait for the child: {error}"))
                })?,
                false,
            ),
            Err(_) => {
                let _ = child.kill().await;
                (
                    child.wait().await.map_err(|error| {
                        CoreError::Denied(format!("cannot reap the child: {error}"))
                    })?,
                    true,
                )
            }
        };

    let _ = tokio::time::timeout(PIPE_GRACE, async {
        for task in &mut pipes.0 {
            let _ = task.await;
        }
    })
    .await;

    Ok(json!({
        "code": status.code(),
        "timed_out": timed_out,
        "truncated": stdout.truncated() || stderr.truncated(),
        "stdout": stdout.text(),
        "stderr": stderr.text(),
    }))
}

struct Pipes(Vec<JoinHandle<()>>);

impl Drop for Pipes {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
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

fn spawn_pipe<R>(mut pipe: R, capture: Capture) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => capture.append(&buffer[..read]),
            }
        }
    })
}
