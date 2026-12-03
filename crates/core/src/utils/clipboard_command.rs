use std::{process::Stdio, time::Duration};

use tokio::{io::AsyncReadExt, io::AsyncWriteExt, process::Command};

use super::platform::HostPlatform;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardCommandOptions {
    pub input: Option<String>,
    pub timeout: Option<Duration>,
    pub max_buffer_bytes: Option<usize>,
}

impl ClipboardCommandOptions {
    pub fn with_timeout(milliseconds: u64) -> Self {
        Self {
            timeout: Some(Duration::from_millis(milliseconds)),
            ..Self::default()
        }
    }

    pub fn with_input(input: impl Into<String>, milliseconds: u64) -> Self {
        Self {
            input: Some(input.into()),
            timeout: Some(Duration::from_millis(milliseconds)),
            ..Self::default()
        }
    }
}

/// Run a clipboard tool. `None` means the command failed; an empty buffer is a successful result.
///
/// Clipboard writers can daemonize, so they get no output pipe to retain. On POSIX they leave this process's
/// group so Ctrl+Z suspend does not stop the clipboard owner. They run from `/`: clipboard tools ignore the
/// cwd, WSL cannot start Windows executables from a long `\\wsl.localhost\...` cwd, and daemons must not pin it.
pub async fn run_clipboard_command(
    platform: HostPlatform,
    command: &str,
    args: &[String],
    options: &ClipboardCommandOptions,
) -> Option<Vec<u8>> {
    let capture_output = options.input.is_none();
    let mut builder = Command::new(command);
    builder
        .args(args)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(if capture_output {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    if platform != HostPlatform::Win32 {
        builder.process_group(0);
    }
    #[cfg(windows)]
    builder.creation_flags(0x0800_0000);
    let _ = platform;
    let mut child = builder.spawn().ok()?;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let input = options.input.clone().unwrap_or_default().into_bytes();
    let max_buffer = options.max_buffer_bytes.unwrap_or(50 * 1024 * 1024);
    let timeout = options.timeout.unwrap_or(Duration::from_millis(3000));

    let run = async {
        let write_input = async {
            if let Some(mut pipe) = stdin.take() {
                let _ = pipe.write_all(&input).await;
                let _ = pipe.shutdown().await;
            }
        };
        let read_output = async {
            let mut collected: Vec<u8> = Vec::new();
            if let Some(pipe) = stdout.as_mut() {
                let mut chunk = [0u8; 8192];
                loop {
                    let read = pipe.read(&mut chunk).await.ok()?;
                    if read == 0 {
                        break;
                    }
                    if collected.len() + read > max_buffer {
                        return None;
                    }
                    collected.extend_from_slice(&chunk[..read]);
                }
            }
            Some(collected)
        };
        let (_, collected) = tokio::join!(write_input, read_output);
        let collected = collected?;
        let status = child.wait().await.ok()?;
        status.success().then_some(collected)
    };
    tokio::time::timeout(timeout, run).await.unwrap_or_default()
}
