use base64::{Engine, engine::general_purpose::STANDARD};
use std::env;
use std::io::{self, Write, stdout};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;

async fn pipe(program: &str, args: &[&str], bytes: &[u8]) -> io::Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(mut input) = child.stdin.take() {
        input.write_all(bytes).await?;
    }
    if child.wait().await?.success() {
        Ok(())
    } else {
        Err(io::Error::other("clipboard helper failed"))
    }
}

async fn native(text: &str) -> bool {
    if env::var_os("SSH_CONNECTION").is_some() || env::var_os("SSH_TTY").is_some() {
        return false;
    }
    if cfg!(target_os = "macos") {
        return pipe("pbcopy", &[], text.as_bytes()).await.is_ok();
    }
    if cfg!(windows) {
        let bytes: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        return pipe("clip.exe", &[], &bytes).await.is_ok();
    }
    if env::var_os("WAYLAND_DISPLAY").is_some()
        && pipe("wl-copy", &[], text.as_bytes()).await.is_ok()
    {
        return true;
    }
    env::var_os("DISPLAY").is_some()
        && (pipe("xsel", &["--clipboard", "--input"], text.as_bytes())
            .await
            .is_ok()
            || pipe("xclip", &["-selection", "clipboard"], text.as_bytes())
                .await
                .is_ok())
}

fn osc52(mut output: impl Write, text: &str) -> io::Result<()> {
    write!(output, "\x1b]52;c;{}\x07", STANDARD.encode(text))?;
    output.flush()
}

pub async fn copy(text: &str) -> io::Result<&'static str> {
    if timeout(Duration::from_millis(600), native(text))
        .await
        .unwrap_or(false)
    {
        Ok("已复制到系统剪贴板")
    } else {
        osc52(stdout().lock(), text)?;
        Ok("已向终端发送复制请求 · OSC 52")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_clipboard_encodes_the_complete_selection_as_one_command() {
        let mut bytes = Vec::new();
        osc52(&mut bytes, "中文\n\x1b").unwrap();
        assert_eq!(bytes, b"\x1b]52;c;5Lit5paHChs=\x07");
    }
}
