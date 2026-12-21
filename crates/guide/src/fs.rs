use serde::Deserialize;
use std::time::Duration;
use tools::{Result, ToolRequest, ToolStream, tool, tool_router};
use topic::fs::{ExecArgs, Fs, ReadArgs, ReadResult, ScanArgs, ScanResult, WriteArgs, WriteResult};

pub struct FsTools(pub Fs);

fn exec_timeout(request: &ToolRequest) -> Duration {
    ExecArgs::deserialize(&request.arguments)
        .map(|args| args.timeout())
        .unwrap_or_default()
        + Duration::from_secs(1)
}

#[tool_router(host, source = "fs")]
impl FsTools {
    #[tool(description = "Read a file's size and text, omitting binary content.")]
    async fn read(&self, args: ReadArgs) -> Result<ReadResult> {
        self.0.read(args).await
    }

    #[tool(description = "Write text to a file and create missing parent directories.")]
    async fn write(&self, args: WriteArgs) -> Result<WriteResult> {
        self.0.write(args).await
    }

    #[tool(description = "List directory entries without following symbolic links.")]
    async fn scan(&self, args: ScanArgs) -> Result<ScanResult> {
        self.0.scan(args).await
    }

    #[tool(
        stream,
        description = "Run a non-interactive program without a shell and stream stdout and stderr.",
        timeout = exec_timeout
    )]
    fn exec(&self, args: ExecArgs) -> ToolStream<'_> {
        self.0.exec(args)
    }
}

#[cfg(test)]
mod tests {
    use super::{Fs, FsTools, ReadArgs};
    use futures::StreamExt;
    use serde_json::{Value, json};
    use std::path::Path;
    use std::time::Duration;
    use std::{env, fs};
    use tempfile::tempdir;
    use tokio::time::{Instant, timeout};
    use tools::{CallCtx, ToolChunk, ToolDelta, ToolHost, ToolRequest, ToolStream};
    use topic::fs::OUTPUT_LIMIT;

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
    async fn routed_reads_serialize_the_direct_result_without_binary_content() {
        let dir = tempdir().expect("dir");
        let path = dir.path().join("binary");
        fs::write(&path, b"a\0b").expect("write");
        let host = FsTools(Fs(env::current_dir().unwrap()));
        let result = host
            .0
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
        let host = FsTools(Fs(env::current_dir().unwrap()));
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
        let host = FsTools(Fs(env::current_dir().unwrap()));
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
        let host = FsTools(Fs(env::current_dir().unwrap()));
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
        let host = FsTools(Fs(env::current_dir().unwrap()));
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
        let host = FsTools(Fs(env::current_dir().unwrap()));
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
