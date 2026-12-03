use std::time::Duration;

use tokio::{io::AsyncReadExt, process::Command};

use crate::core::{
    extensions::{ExecRequest, ExecResult, ExtensionResult},
    session_environment::SessionEnvironment,
};

const DEFAULT_MAX_BUFFER: usize = 256 * 1024 * 1024;
const FORCE_KILL_DELAY: Duration = Duration::from_secs(5);
const POST_EXIT_DRAIN: Duration = Duration::from_millis(100);

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

fn terminate(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        use crate::utils::shell::{KillSignal, ProcessControl, SystemProcessControl};
        if SystemProcessControl
            .signal_process(pid, KillSignal::Terminate)
            .is_ok()
        {
            return;
        }
    }
    let _ = child.start_kill();
}

fn force_kill(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
}

pub async fn exec_command(
    environment: &SessionEnvironment,
    request: ExecRequest,
) -> ExtensionResult<ExecResult> {
    let options = request.options;
    let max_buffer = options.max_buffer.unwrap_or(DEFAULT_MAX_BUFFER);
    let cwd = match options.cwd {
        Some(cwd) if cwd.is_absolute() => cwd,
        Some(cwd) => environment.cwd().join(cwd),
        None => environment.cwd().to_path_buf(),
    };
    let mut child = Command::new(&request.command)
        .args(&request.args)
        .current_dir(cwd)
        .env_clear()
        .envs(environment.env_vars())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or("Cannot read the command output")?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or("Cannot read the command output")?;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut out_chunk = vec![0_u8; 8192];
    let mut err_chunk = vec![0_u8; 8192];
    let (mut out_open, mut err_open) = (true, true);
    let (mut killed, mut truncated) = (false, false);
    let mut total = 0_usize;
    let mut status = None;
    let timeout = tokio::time::sleep(options.timeout.unwrap_or(Duration::MAX / 4));
    tokio::pin!(timeout);
    let escalation = tokio::time::sleep(Duration::MAX / 4);
    tokio::pin!(escalation);
    let mut escalating = false;
    let drain = tokio::time::sleep(Duration::MAX / 4);
    tokio::pin!(drain);
    let mut draining = false;
    let signal = options.signal.clone();
    while status.is_none() || out_open || err_open {
        tokio::select! {
            read = stdout.read(&mut out_chunk), if out_open => match read {
                Ok(0) | Err(_) => out_open = false,
                Ok(count) => {
                    let keep = count.min(max_buffer.saturating_sub(total));
                    stdout_bytes.extend_from_slice(&out_chunk[..keep]);
                    total += keep;
                    truncated |= keep < count;
                    if status.is_some() {
                        drain.as_mut().reset(tokio::time::Instant::now() + POST_EXIT_DRAIN);
                    }
                }
            },
            read = stderr.read(&mut err_chunk), if err_open => match read {
                Ok(0) | Err(_) => err_open = false,
                Ok(count) => {
                    let keep = count.min(max_buffer.saturating_sub(total));
                    stderr_bytes.extend_from_slice(&err_chunk[..keep]);
                    total += keep;
                    truncated |= keep < count;
                    if status.is_some() {
                        drain.as_mut().reset(tokio::time::Instant::now() + POST_EXIT_DRAIN);
                    }
                }
            },
            exited = child.wait(), if status.is_none() => {
                status = Some(exited.map_err(|error| error.to_string())?);
                draining = true;
                drain.as_mut().reset(tokio::time::Instant::now() + POST_EXIT_DRAIN);
            }
            () = &mut timeout, if options.timeout.is_some() && !killed && status.is_none() => {
                killed = true;
                terminate(&mut child);
                escalating = true;
                escalation.as_mut().reset(tokio::time::Instant::now() + FORCE_KILL_DELAY);
            }
            () = async { match &signal { Some(token) => token.cancelled().await, None => std::future::pending().await } }, if !killed && status.is_none() => {
                killed = true;
                terminate(&mut child);
                escalating = true;
                escalation.as_mut().reset(tokio::time::Instant::now() + FORCE_KILL_DELAY);
            }
            () = &mut escalation, if escalating && status.is_none() => {
                escalating = false;
                force_kill(&mut child);
            }
            () = &mut drain, if draining => {
                out_open = false;
                err_open = false;
            }
        }
        if truncated && !killed && status.is_none() {
            killed = true;
            force_kill(&mut child);
            out_open = false;
            err_open = false;
        }
    }
    let status = match status {
        Some(status) => status,
        None => child.wait().await.map_err(|error| error.to_string())?,
    };
    let mut code = exit_code(status);
    if truncated && code == 0 {
        code = 1;
    }
    Ok(ExecResult {
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        code,
        killed,
        truncated,
    })
}
