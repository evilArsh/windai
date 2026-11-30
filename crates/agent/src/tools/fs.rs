use super::{BuiltinContext, Factory, Tool, ToolHost};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use schemars::{Schema, schema_for};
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

const READ: &str = "fs_read";
const WRITE: &str = "fs_write";
const SCAN: &str = "fs_scan";
const EXEC: &str = "fs_exec";

pub(super) fn factories() -> Vec<Factory> {
    vec![read_factory, write_factory, scan_factory, exec_factory]
}

fn read_factory(_: &BuiltinContext) -> Arc<dyn ToolHost> {
    Arc::new(FsRead::new())
}

fn write_factory(_: &BuiltinContext) -> Arc<dyn ToolHost> {
    Arc::new(FsWrite::new())
}

fn scan_factory(_: &BuiltinContext) -> Arc<dyn ToolHost> {
    Arc::new(FsScan::new())
}

fn exec_factory(_: &BuiltinContext) -> Arc<dyn ToolHost> {
    Arc::new(FsExec::new())
}

#[derive(Clone)]
pub struct FsRead {
    tool: Tool,
}

impl FsRead {
    pub fn new() -> Self {
        Self {
            tool: tool(
                READ,
                "Read a file. Returns the file size and the requested text slice; binary content is not returned.",
                schema_for!(ReadArgs),
            ),
        }
    }
}

impl Default for FsRead {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolHost for FsRead {
    async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        self.tool.validate_call(name, &arguments)?;
        read(arguments).await
    }

    fn list_tools(&self) -> Vec<Tool> {
        vec![self.tool.clone()]
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        (self.tool.name == name).then_some(&self.tool)
    }
}

#[derive(Clone)]
pub struct FsWrite {
    tool: Tool,
}

impl FsWrite {
    pub fn new() -> Self {
        Self {
            tool: tool(
                WRITE,
                "Write text to a file, creating parent directories as needed.",
                schema_for!(WriteArgs),
            ),
        }
    }
}

impl Default for FsWrite {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolHost for FsWrite {
    async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        self.tool.validate_call(name, &arguments)?;
        write(arguments).await
    }

    fn list_tools(&self) -> Vec<Tool> {
        vec![self.tool.clone()]
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        (self.tool.name == name).then_some(&self.tool)
    }
}

#[derive(Clone)]
pub struct FsScan {
    tool: Tool,
}

impl FsScan {
    pub fn new() -> Self {
        Self {
            tool: tool(
                SCAN,
                "List a directory tree, skipping hidden and dependency directories.",
                schema_for!(ScanArgs),
            ),
        }
    }
}

impl Default for FsScan {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolHost for FsScan {
    async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        self.tool.validate_call(name, &arguments)?;
        scan(arguments).await
    }

    fn list_tools(&self) -> Vec<Tool> {
        vec![self.tool.clone()]
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        (self.tool.name == name).then_some(&self.tool)
    }
}

#[derive(Clone)]
pub struct FsExec {
    tool: Tool,
}

impl FsExec {
    pub fn new() -> Self {
        Self {
            tool: tool(
                EXEC,
                "Run a program directly, without a shell, and capture its output.",
                schema_for!(ExecArgs),
            ),
        }
    }
}

impl Default for FsExec {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolHost for FsExec {
    async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        self.tool.validate_call(name, &arguments)?;
        exec(arguments).await
    }

    fn list_tools(&self) -> Vec<Tool> {
        vec![self.tool.clone()]
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        (self.tool.name == name).then_some(&self.tool)
    }
}

fn tool(name: &str, description: &str, input: Schema) -> Tool {
    Tool {
        name: name.into(),
        description: description.into(),
        input: Some(input),
        mode: true,
        fork: false,
        approval: true,
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// Path of the file to read.
    path: String,
    /// Byte offset to start reading from. Defaults to 0.
    offset: Option<u64>,
    /// Maximum number of bytes to read. Defaults to 1 MiB; larger values are capped.
    limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// Path of the file to write.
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
    /// Directory to scan.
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
    /// Working directory. Defaults to the process working directory.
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

async fn read(arguments: Value) -> Result<Value> {
    let args: ReadArgs = parse(arguments)?;
    blocking(move || read_blocking(args)).await
}

fn read_blocking(args: ReadArgs) -> Result<Value> {
    let path = PathBuf::from(&args.path);
    let limit = match args.limit {
        Some(0) => return Err(CoreError::Denied("limit must be positive".into())),
        Some(limit) => limit.min(READ_LIMIT_MAX),
        None => READ_LIMIT_MAX,
    };
    let meta = std::fs::metadata(&path).map_err(|error| io_error(&path, error))?;
    if meta.is_dir() {
        return Err(CoreError::Denied(format!("{} is a directory", args.path)));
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
        "path": args.path,
        "size": size,
        "binary": binary,
        "truncated": truncated,
    });
    if !binary && let Ok(content) = String::from_utf8(buffer) {
        result["content"] = Value::String(content);
    }
    Ok(result)
}

async fn write(arguments: Value) -> Result<Value> {
    let args: WriteArgs = parse(arguments)?;
    blocking(move || write_blocking(args)).await
}

fn write_blocking(args: WriteArgs) -> Result<Value> {
    let path = PathBuf::from(&args.path);
    if path.is_dir() {
        return Err(CoreError::Denied(format!("{} is a directory", args.path)));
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
    Ok(json!({ "path": args.path, "bytes": bytes }))
}

async fn scan(arguments: Value) -> Result<Value> {
    let args: ScanArgs = parse(arguments)?;
    let limit = match args.limit {
        Some(0) => return Err(CoreError::Denied("limit must be positive".into())),
        Some(limit) => limit,
        None => 2000,
    };
    blocking(move || scan_blocking(args, limit)).await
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

fn scan_blocking(args: ScanArgs, limit: usize) -> Result<Value> {
    let root = PathBuf::from(&args.path);
    if !root.is_dir() {
        return Err(CoreError::Denied(format!(
            "{} is not a directory",
            args.path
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
        "root": args.path,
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

async fn exec(arguments: Value) -> Result<Value> {
    let args: ExecArgs = parse(arguments)?;
    let timeout = match args.timeout_ms {
        Some(0) => return Err(CoreError::Denied("timeout_ms must be positive".into())),
        Some(value) => value,
        None => 30_000,
    };
    let cwd = match args.cwd {
        Some(cwd) => PathBuf::from(cwd),
        None => std::env::current_dir().map_err(|error| {
            CoreError::Denied(format!("cannot read the current directory: {error}"))
        })?,
    };
    if !cwd.is_dir() {
        return Err(CoreError::Denied(format!(
            "cwd is not a directory: {}",
            cwd.display()
        )));
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::time::Instant;
    use tempfile::TempDir;

    const HELPER: &str = r#"
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("echo") => println!("{}", args[1..].join(" ")),
        Some("env") => print!("{}", std::env::var(&args[1]).unwrap_or_default()),
        Some("fail") => {
            eprint!("boom");
            std::process::exit(3);
        }
        Some("big") => {
            let chunk = "x".repeat(1024);
            for _ in 0..64 {
                print!("{chunk}");
            }
        }
        Some("sleep") => std::thread::sleep(Duration::from_millis(args[1].parse().unwrap())),
        Some("touch") => {
            std::thread::sleep(Duration::from_millis(args[2].parse().unwrap()));
            std::fs::File::create(&args[1]).unwrap();
        }
        Some("hold") => {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("sleep")
                .arg("800")
                .stdout(std::process::Stdio::inherit())
                .spawn()
                .unwrap();
            let _ = child.id();
        }
        _ => {}
    }
}
"#;

    fn helper() -> &'static str {
        static BUILD: OnceLock<PathBuf> = OnceLock::new();
        BUILD
            .get_or_init(|| {
                let directory =
                    std::env::temp_dir().join(format!("windai-fs-helper-{}", std::process::id()));
                std::fs::create_dir_all(&directory).expect("create the helper directory");
                let source = directory.join("helper.rs");
                std::fs::write(&source, HELPER).expect("write the helper source");
                let binary = directory.join(if cfg!(windows) {
                    "helper.exe"
                } else {
                    "helper"
                });
                let rustc = option_env!("RUSTC").unwrap_or("rustc");
                let status = std::process::Command::new(rustc)
                    .arg("--edition=2021")
                    .arg("-o")
                    .arg(&binary)
                    .arg(&source)
                    .status()
                    .expect("run rustc");
                assert!(status.success(), "compiling the helper failed");
                binary
            })
            .to_str()
            .expect("the helper path must be utf-8")
    }

    fn write_file(root: &Path, relative: &[&str], content: &[u8]) -> PathBuf {
        let path = relative
            .iter()
            .fold(root.to_path_buf(), |path, part| path.join(part));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create the parent directory");
        }
        std::fs::write(&path, content).expect("write the file");
        path
    }

    fn entries(result: &Value) -> Vec<(String, String)> {
        result["entries"]
            .as_array()
            .expect("entries must be an array")
            .iter()
            .map(|entry| {
                (
                    entry["path"].as_str().expect("path").to_string(),
                    entry["kind"].as_str().expect("kind").to_string(),
                )
            })
            .collect()
    }

    fn relative(parts: &[&str]) -> String {
        parts
            .iter()
            .fold(PathBuf::new(), |path, part| path.join(part))
            .to_string_lossy()
            .into_owned()
    }

    #[tokio::test]
    async fn read_returns_text_and_metadata() {
        let directory = TempDir::new().unwrap();
        let path = write_file(directory.path(), &["hello.txt"], "你好世界".as_bytes());
        let result = FsRead::new()
            .call(READ, json!({"path": path.to_string_lossy()}))
            .await
            .unwrap();
        assert_eq!(result["path"], json!(path.to_string_lossy()));
        assert_eq!(result["size"], json!(12));
        assert_eq!(result["binary"], json!(false));
        assert_eq!(result["truncated"], json!(false));
        assert_eq!(result["content"], json!("你好世界"));
    }

    #[tokio::test]
    async fn read_honours_the_byte_offset_and_limit() {
        let directory = TempDir::new().unwrap();
        let path = write_file(directory.path(), &["value.txt"], b"hello world");
        let result = read(json!({
            "path": path.to_string_lossy(),
            "offset": 6,
        }))
        .await
        .unwrap();
        assert_eq!(result["content"], json!("world"));
        assert_eq!(result["truncated"], json!(false));

        let result = read(json!({
            "path": path.to_string_lossy(),
            "limit": 5,
        }))
        .await
        .unwrap();
        assert_eq!(result["content"], json!("hello"));
        assert_eq!(result["truncated"], json!(true));
    }

    #[tokio::test]
    async fn read_caps_the_limit_at_one_mebibyte() {
        let directory = TempDir::new().unwrap();
        let content = vec![b'a'; READ_LIMIT_MAX as usize + 10];
        let path = write_file(directory.path(), &["large.txt"], &content);
        let result = read(json!({
            "path": path.to_string_lossy(),
            "limit": u64::MAX,
        }))
        .await
        .unwrap();
        assert_eq!(
            result["content"].as_str().unwrap().len(),
            READ_LIMIT_MAX as usize
        );
        assert_eq!(result["truncated"], json!(true));
    }

    #[tokio::test]
    async fn read_reports_binary_content_without_returning_it() {
        let directory = TempDir::new().unwrap();
        for (name, content) in [
            ("nul.txt", b"abc\0def".as_slice()),
            ("invalid.txt", [0xff, 0xfe].as_slice()),
        ] {
            let path = write_file(directory.path(), &[name], content);
            let result = read(json!({"path": path.to_string_lossy()})).await.unwrap();
            assert_eq!(result["binary"], json!(true), "{name}");
            assert!(result.get("content").is_none(), "{name}");
        }
    }

    #[tokio::test]
    async fn read_beyond_the_end_returns_empty_content() {
        let directory = TempDir::new().unwrap();
        let path = write_file(directory.path(), &["small.txt"], b"hello");
        let result = read(json!({"path": path.to_string_lossy(), "offset": 100}))
            .await
            .unwrap();
        assert_eq!(result["content"], json!(""));
        assert_eq!(result["truncated"], json!(false));
    }

    #[tokio::test]
    async fn read_rejects_a_zero_limit_and_directories() {
        let directory = TempDir::new().unwrap();
        let path = write_file(directory.path(), &["value.txt"], b"hello");
        assert!(
            read(json!({"path": path.to_string_lossy(), "limit": 0}))
                .await
                .is_err()
        );
        assert!(
            read(json!({"path": directory.path().to_string_lossy()}))
                .await
                .is_err()
        );
        assert!(
            read(json!({"path": path.to_string_lossy(), "unknown": true}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn read_rejects_negative_and_non_integer_parameters() {
        let directory = TempDir::new().unwrap();
        let path = write_file(directory.path(), &["value.txt"], b"hello");
        for invalid in [json!(-1), json!(1.5)] {
            let result = read(json!({"path": path.to_string_lossy(), "offset": invalid})).await;
            assert!(result.is_err(), "{invalid}");
        }
    }

    #[tokio::test]
    async fn write_creates_parents_and_appends() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("nested").join("value.txt");
        let host = FsWrite::new();
        let first = host
            .call(
                WRITE,
                json!({
                    "path": path.to_string_lossy(),
                    "data": "hello",
                }),
            )
            .await
            .unwrap();
        assert_eq!(first["bytes"], json!(5));
        let appended = host
            .call(
                WRITE,
                json!({
                    "path": path.to_string_lossy(),
                    "data": " world",
                    "append": true,
                }),
            )
            .await
            .unwrap();
        assert_eq!(appended["bytes"], json!(6));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world");
        host.call(
            WRITE,
            json!({
                "path": path.to_string_lossy(),
                "data": "replaced",
            }),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced");
    }

    #[tokio::test]
    async fn write_rejects_a_directory() {
        let directory = TempDir::new().unwrap();
        let result = write(json!({
            "path": directory.path().to_string_lossy(),
            "data": "value",
        }))
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn scan_lists_relative_paths_with_sizes() {
        let directory = TempDir::new().unwrap();
        write_file(directory.path(), &["a.txt"], b"aaa");
        write_file(directory.path(), &["sub", "b.txt"], b"bbbb");
        let result = FsScan::new()
            .call(SCAN, json!({"path": directory.path().to_string_lossy()}))
            .await
            .unwrap();
        assert_eq!(result["root"], json!(directory.path().to_string_lossy()));
        assert_eq!(result["truncated"], json!(false));
        assert_eq!(
            entries(&result),
            [
                (relative(&["a.txt"]), "file".into()),
                (relative(&["sub"]), "dir".into()),
                (relative(&["sub", "b.txt"]), "file".into()),
            ]
        );
        assert_eq!(result["entries"][0]["size"], json!(3));
        assert!(result["entries"][1].get("size").is_none());
    }

    #[tokio::test]
    async fn scan_skips_hidden_and_dependency_directories() {
        let directory = TempDir::new().unwrap();
        write_file(directory.path(), &[".git", "config"], b"cfg");
        write_file(directory.path(), &[".skills", "SKILL.md"], b"skill");
        write_file(directory.path(), &[".agents", "notes.md"], b"notes");
        write_file(directory.path(), &["node_modules", "x.js"], b"x");
        write_file(directory.path(), &["target", "x"], b"x");
        write_file(directory.path(), &["keep.txt"], b"keep");
        let result = scan(json!({"path": directory.path().to_string_lossy()}))
            .await
            .unwrap();
        assert_eq!(
            entries(&result),
            [
                (relative(&[".agents"]), "dir".into()),
                (relative(&[".agents", "notes.md"]), "file".into()),
                (relative(&[".skills"]), "dir".into()),
                (relative(&[".skills", "SKILL.md"]), "file".into()),
                (relative(&["keep.txt"]), "file".into()),
            ]
        );
    }

    #[tokio::test]
    async fn scan_honours_the_depth_and_recursive_flag() {
        let directory = TempDir::new().unwrap();
        write_file(directory.path(), &["sub", "deep", "c.txt"], b"c");
        let path = directory.path().to_string_lossy().into_owned();
        for arguments in [
            json!({"path": path, "max_depth": 0}),
            json!({"path": path, "recursive": false}),
            json!({"path": path, "recursive": false, "max_depth": 5}),
        ] {
            let result = scan(arguments.clone()).await.unwrap();
            assert_eq!(
                entries(&result),
                [(relative(&["sub"]), "dir".into())],
                "{arguments}"
            );
        }
        let result = scan(json!({"path": path, "max_depth": 1})).await.unwrap();
        assert_eq!(
            entries(&result),
            [
                (relative(&["sub"]), "dir".into()),
                (relative(&["sub", "deep"]), "dir".into()),
            ]
        );
        let result = scan(json!({"path": path})).await.unwrap();
        assert_eq!(
            entries(&result),
            [
                (relative(&["sub"]), "dir".into()),
                (relative(&["sub", "deep"]), "dir".into()),
                (relative(&["sub", "deep", "c.txt"]), "file".into()),
            ]
        );
    }

    #[tokio::test]
    async fn scan_uses_the_call_limit_even_above_the_default() {
        let directory = TempDir::new().unwrap();
        for index in 0..2001 {
            write_file(directory.path(), &[&format!("{index}.txt")], b"x");
        }
        let host = FsScan::new();
        let path = directory.path().to_string_lossy();
        let result = host
            .call(SCAN, json!({"path": path, "limit": 2001}))
            .await
            .unwrap();
        assert_eq!(result["entries"].as_array().unwrap().len(), 2001);
        assert_eq!(result["truncated"], false);
        let result = host.call(SCAN, json!({"path": path})).await.unwrap();
        assert_eq!(result["entries"].as_array().unwrap().len(), 2000);
        assert_eq!(result["truncated"], true);
    }

    #[tokio::test]
    async fn scan_truncates_only_when_entries_are_left_over() {
        let directory = TempDir::new().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            write_file(directory.path(), &[name], b"x");
        }
        let path = directory.path().to_string_lossy().into_owned();
        let result = scan(json!({"path": path, "limit": 2})).await.unwrap();
        assert_eq!(entries(&result).len(), 2);
        assert_eq!(result["truncated"], json!(true));

        let result = scan(json!({"path": path, "limit": 3})).await.unwrap();
        assert_eq!(entries(&result).len(), 3);
        assert_eq!(result["truncated"], json!(false));
    }

    #[tokio::test]
    async fn scan_rejects_a_missing_root_and_a_zero_limit() {
        let directory = TempDir::new().unwrap();
        let missing = directory.path().join("missing");
        assert!(
            scan(json!({"path": missing.to_string_lossy()}))
                .await
                .is_err()
        );
        assert!(
            scan(json!({"path": directory.path().to_string_lossy(), "limit": 0}),)
                .await
                .is_err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_reports_symlinks_without_following_them() {
        let directory = TempDir::new().unwrap();
        write_file(directory.path(), &["sub", "b.txt"], b"bbbb");
        std::os::unix::fs::symlink("sub", directory.path().join("link")).unwrap();
        let result = scan(json!({"path": directory.path().to_string_lossy()}))
            .await
            .unwrap();
        assert_eq!(
            entries(&result),
            [
                (relative(&["link"]), "symlink".into()),
                (relative(&["sub"]), "dir".into()),
                (relative(&["sub", "b.txt"]), "file".into()),
            ]
        );
        assert!(result["entries"][0].get("size").is_none());
    }

    #[tokio::test]
    async fn exec_passes_arguments_and_environment() {
        let host = FsExec::new();
        let result = host
            .call(
                EXEC,
                json!({"command": helper(), "args": ["echo", "a", "b"]}),
            )
            .await
            .unwrap();
        assert_eq!(result["stdout"], json!("a b\n"));
        assert_eq!(result["stderr"], json!(""));
        assert_eq!(result["code"], json!(0));
        assert_eq!(result["timed_out"], json!(false));

        let result = host
            .call(
                EXEC,
                json!({
                    "command": helper(),
                    "args": ["env", "WIND_TEST"],
                    "env": {"WIND_TEST": "value"},
                }),
            )
            .await
            .unwrap();
        assert_eq!(result["stdout"], json!("value"));
    }

    #[tokio::test]
    async fn exec_reports_a_nonzero_exit_code() {
        let result = exec(json!({"command": helper(), "args": ["fail"]}))
            .await
            .unwrap();
        assert_eq!(result["code"], json!(3));
        assert_eq!(result["stderr"], json!("boom"));
        assert_eq!(result["timed_out"], json!(false));
    }

    #[tokio::test]
    async fn exec_truncates_large_output_but_drains_the_pipe() {
        let result = exec(json!({"command": helper(), "args": ["big"]}))
            .await
            .unwrap();
        assert_eq!(result["stdout"].as_str().unwrap().len(), OUTPUT_LIMIT);
        assert_eq!(result["truncated"], json!(true));
        assert_eq!(result["timed_out"], json!(false));
    }

    #[tokio::test]
    async fn exec_times_out_and_returns_the_captured_output() {
        let started = Instant::now();
        let host = FsExec::new();
        let result = host
            .call(
                EXEC,
                json!({"command": helper(), "args": ["sleep", "5000"], "timeout_ms": 50}),
            )
            .await
            .unwrap();
        assert_eq!(result["timed_out"], json!(true));
        assert!(started.elapsed() < Duration::from_secs(3));
        let result = host
            .call(
                EXEC,
                json!({"command": helper(), "args": ["sleep", "100"], "timeout_ms": 5000}),
            )
            .await
            .unwrap();
        assert_eq!(result["timed_out"], false);
        assert_eq!(result["code"], 0);
    }

    #[tokio::test]
    async fn exec_does_not_wait_for_a_descendant_holding_the_pipe() {
        let started = Instant::now();
        let result = exec(json!({"command": helper(), "args": ["hold"]}))
            .await
            .unwrap();
        assert_eq!(result["timed_out"], json!(false));
        assert_eq!(result["stdout"], json!(""));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn dropping_the_call_kills_the_child() {
        let directory = TempDir::new().unwrap();
        let marker = directory.path().join("marker");
        let future = exec(json!({
            "command": helper(),
            "args": ["touch", marker.to_string_lossy(), "600"],
            "timeout_ms": 5000,
        }));
        let result = tokio::time::timeout(Duration::from_millis(50), future).await;
        assert!(result.is_err(), "the call must still be running");
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(!marker.exists(), "the child must not outlive the call");
    }

    #[tokio::test]
    async fn exec_rejects_invalid_parameters() {
        let directory = TempDir::new().unwrap();
        let missing = directory.path().join("missing");
        for arguments in [
            json!({"command": helper(), "timeout_ms": 0}),
            json!({"command": "definitely-not-a-real-command"}),
            json!({"command": helper(), "cwd": missing.to_string_lossy()}),
            json!({"command": helper(), "unknown": true}),
        ] {
            assert!(exec(arguments.clone()).await.is_err(), "{arguments}");
        }
    }
}
