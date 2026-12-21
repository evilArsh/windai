use super::ExecArgs;
use encoding_rs::UTF_8;
use process_wrap::tokio::CommandWrap;
#[cfg(unix)]
use process_wrap::tokio::ProcessSession;
use serde::Serialize;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tools::{Result, ToolDelta, ToolError};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// Maximum bytes retained per output stream
pub(super) const OUTPUT_LIMIT: usize = 32 * 1024;

/// Time allowed for pipes to drain after the child exits
pub(super) const PIPE_GRACE: Duration = Duration::from_millis(500);

#[derive(Serialize)]
pub(super) struct ExecResult {
    code: Option<i32>,
    timed_out: bool,
    truncated: bool,
    stdout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr: Option<String>,
}

pub(super) async fn run(
    args: ExecArgs,
    cwd: &Path,
    tx: mpsc::Sender<ToolDelta>,
) -> Result<ExecResult> {
    let duration = args.timeout();
    let mut command = Command::new(&args.command);
    command
        .args(args.args)
        .envs(args.env)
        .current_dir(args.cwd.as_deref().unwrap_or(cwd))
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

    let (status, timed_out) = match timeout(duration, child.wait()).await {
        Ok(status) => (status, false),
        Err(_) => {
            let _ = child.start_kill();
            (child.wait().await, true)
        }
    };
    let status =
        status.map_err(|error| ToolError::Denied(format!("cannot wait for the child: {error}")))?;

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
    let mut stdout = stdout.lock().unwrap_or_else(|error| error.into_inner());
    let mut result = ExecResult {
        code: status.code(),
        timed_out,
        truncated: incomplete || stdout.truncated,
        stdout: std::mem::take(&mut stdout.text),
        stderr: None,
    };
    if timed_out || !status.success() {
        let stderr = stderr.lock().unwrap_or_else(|error| error.into_inner());
        let (diagnostics, truncated) = stderr.diagnostics();
        result.stderr = Some(diagnostics.to_owned());
        result.truncated |= truncated;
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
            .map_err(|error| ToolError::Internal(format!("cannot read process output: {error}")))?;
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
    use super::{Capture, OUTPUT_LIMIT, read_pipe};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;
    use tools::ToolDelta;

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
}
