use std::{io, process::ExitStatus, time::Duration};

use tokio::{process::Child, sync::mpsc::UnboundedReceiver, time::Instant};

pub(crate) const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);

/// Activity on a child's output pipes, reported by whoever reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StdioActivity {
    Data,
    StdoutEnded,
    StderrEnded,
}

/// Wait for a child process to terminate without hanging on inherited stdio handles.
///
/// A short-lived child can exit while a detached descendant keeps its stdout/stderr pipe open. Resolving on a
/// fixed deadline measured from exit would lose output still being written. After exit the grace timer is
/// re-armed on every chunk, so an actively writing descendant keeps being read, while a quiet inherited handle
/// releases the wait after the grace elapses.
///
/// `has_stdout` and `has_stderr` tell which pipes exist; `activity` carries the events from their readers.
pub async fn wait_for_child_process(
    child: &mut Child,
    activity: &mut UnboundedReceiver<StdioActivity>,
    has_stdout: bool,
    has_stderr: bool,
) -> io::Result<Option<i32>> {
    wait_for_child_exit(child, activity, has_stdout, has_stderr, || {})
        .await
        .map(|status| status.code())
}

/// Like `wait_for_child_process`, but reports the whole exit status (a signal kill has no code) and calls
/// `on_exit` the moment the child itself exits, which can be well before the pipes close.
pub async fn wait_for_child_exit(
    child: &mut Child,
    activity: &mut UnboundedReceiver<StdioActivity>,
    has_stdout: bool,
    has_stderr: bool,
    on_exit: impl FnMut(),
) -> io::Result<ExitStatus> {
    wait_for_exit_and_stdio(child.wait(), activity, has_stdout, has_stderr, on_exit).await
}

pub(crate) async fn wait_for_exit_and_stdio<T>(
    wait: impl Future<Output = io::Result<T>>,
    activity: &mut UnboundedReceiver<StdioActivity>,
    has_stdout: bool,
    has_stderr: bool,
    mut on_exit: impl FnMut(),
) -> io::Result<T> {
    tokio::pin!(wait);
    let mut stdout_ended = !has_stdout;
    let mut stderr_ended = !has_stderr;
    let mut exit = None;
    let mut idle_deadline: Option<Instant> = None;
    let mut activity_open = true;
    loop {
        if stdout_ended
            && stderr_ended
            && let Some(status) = exit.take()
        {
            return Ok(status);
        }
        let idle = async {
            match idle_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            status = &mut wait, if exit.is_none() => {
                let status = status?;
                exit = Some(status);
                on_exit();
                if !(stdout_ended && stderr_ended) {
                    idle_deadline = Some(Instant::now() + EXIT_STDIO_GRACE);
                }
            }
            event = activity.recv(), if activity_open => match event {
                Some(StdioActivity::Data) => {
                    if exit.is_some() {
                        idle_deadline = Some(Instant::now() + EXIT_STDIO_GRACE);
                    }
                }
                Some(StdioActivity::StdoutEnded) => stdout_ended = true,
                Some(StdioActivity::StderrEnded) => stderr_ended = true,
                None => {
                    activity_open = false;
                    stdout_ended = true;
                    stderr_ended = true;
                }
            },
            () = idle, if exit.is_some() => {
                if let Some(status) = exit {
                    return Ok(status);
                }
            }
        }
    }
}
