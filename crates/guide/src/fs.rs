mod files;
mod process;

use async_stream::try_stream;
use files::{ReadResult, ScanResult, WriteResult};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::pin::pin;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;
use tools::{
    IntoToolResult, Result, ToolChunk, ToolError, ToolRequest, ToolStream, tool, tool_router,
};

pub(super) struct FsTools(pub PathBuf);

/// File and byte range to read
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// Absolute path to the input file
    path: PathBuf,
    /// Starting byte offset. Defaults to 0
    offset: Option<u64>,
    /// Byte limit, at least 1. Default and maximum are 1 MiB
    limit: Option<u64>,
}

/// Destination file and text to write
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// Absolute path to the output file
    path: PathBuf,
    /// UTF-8 text to write
    data: String,
    /// Append to existing contents. Defaults to false (overwrite)
    #[serde(default)]
    append: bool,
}

fn default_true() -> bool {
    true
}

/// Directory and traversal limits
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScanArgs {
    /// Absolute path to the directory to scan
    path: PathBuf,
    /// Descend into subdirectories. Defaults to true
    #[serde(default = "default_true")]
    recursive: bool,
    /// Recursion depth, unlimited by default. Use 0 for direct children only
    max_depth: Option<u32>,
    /// Maximum entries to return, at least 1. Defaults to 2000
    #[schemars(range(min = 1))]
    limit: Option<usize>,
}

/// Program and execution settings
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecArgs {
    /// Executable name or path without arguments or shell syntax
    #[schemars(length(min = 1))]
    command: String,
    /// Arguments in order, one string each. Defaults to an empty list
    #[serde(default)]
    args: Vec<String>,
    /// Override the topic's working directory for this process
    cwd: Option<PathBuf>,
    /// Environment variables to add or override
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Positive timeout in milliseconds. Defaults to 30000
    timeout_ms: Option<NonZeroU64>,
}

impl ExecArgs {
    fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.map_or(30_000, NonZeroU64::get))
    }
}

fn exec_timeout(request: &ToolRequest) -> Duration {
    ExecArgs::deserialize(&request.arguments)
        .map(|args| args.timeout() + process::PIPE_GRACE)
        .unwrap_or_default()
        + Duration::from_secs(1)
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T> {
    spawn_blocking(task)
        .await
        .map_err(|error| ToolError::Internal(format!("blocking task failed: {error}")))?
        .map_err(ToolError::from_service)
}

#[tool_router(host, source = "fs")]
impl FsTools {
    #[tool(description = "Read a file's size and text, omitting binary content.")]
    async fn read(&self, args: ReadArgs) -> Result<ReadResult> {
        blocking(move || files::read(args.path, args.offset.unwrap_or_default(), args.limit)).await
    }

    #[tool(description = "Write text to a file and create missing parent directories.")]
    async fn write(&self, args: WriteArgs) -> Result<WriteResult> {
        blocking(move || files::write(args.path, &args.data, args.append)).await
    }

    #[tool(description = "List directory entries without following symbolic links.")]
    async fn scan(&self, args: ScanArgs) -> Result<ScanResult> {
        let depth = if args.recursive {
            args.max_depth
        } else {
            Some(0)
        };
        blocking(move || files::scan(args.path, depth, args.limit)).await
    }

    #[tool(
        stream,
        description = "Run a non-interactive program without a shell and stream stdout and stderr.",
        timeout = exec_timeout
    )]
    fn exec(&self, args: ExecArgs) -> ToolStream<'_> {
        Box::pin(try_stream! {
            let (tx, mut rx) = mpsc::channel(16);
            let mut run = pin!(process::run(args, &self.0, tx));
            let result = loop {
                tokio::select! {
                    result = &mut run => break result,
                    Some(output) = rx.recv() => yield ToolChunk::Delta(output),
                }
            };
            while let Ok(output) = rx.try_recv() {
                yield ToolChunk::Delta(output);
            }
            yield ToolChunk::Finish(result?.into_tool_result()?);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{FsTools, process::OUTPUT_LIMIT};
    use futures::StreamExt;
    use serde_json::{Value, json};
    use std::path::Path;
    use std::time::Duration;
    use std::{env, fs};
    use tempfile::tempdir;
    use tokio::time::{Instant, timeout};
    use tools::{CallCtx, ToolChunk, ToolDelta, ToolHost, ToolRequest, ToolStream};

    fn call<'a>(host: &'a FsTools, name: &str, arguments: Value) -> ToolStream<'a> {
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
    async fn binary_reads_return_metadata_without_content() {
        let dir = tempdir().expect("dir");
        let path = dir.path().join("binary");
        fs::write(&path, b"a\0b").expect("write");
        let host = FsTools(env::current_dir().unwrap());
        let result = finish(call(&host, "read", json!({"path":path}))).await;
        assert_eq!(
            result,
            json!({"path":path, "size":3, "binary":true, "truncated":false})
        );
    }

    #[tokio::test]
    async fn requires_absolute_paths_and_scans_all_directories() {
        let dir = tempdir().expect("dir");
        let host = FsTools(env::current_dir().unwrap());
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
        let host = FsTools(env::current_dir().unwrap());
        let actual = finish(call(&host, "exec", json!({"command":"whoami"}))).await;
        assert_eq!(actual["code"], 0);
        assert!(!actual["stdout"].as_str().unwrap().trim().is_empty());
        for params in [
            json!({}),
            json!({"command":""}),
            json!({"command":"pwd","args":true}),
            json!({"command":"whoami","timeout_ms":0}),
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
        let host = FsTools(env::current_dir().unwrap());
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
        let host = FsTools(env::current_dir().unwrap());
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
        let host = FsTools(env::current_dir().unwrap());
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
