use std::{io, time::Duration};

const STDOUT_FLUSH_TIMEOUT: Duration = Duration::from_millis(1000);

/// Wait until `flush` has written everything queued before this call, for at most one second.
/// The timeout keeps a stalled terminal from blocking exit.
pub async fn flush_with<F>(flush: F)
where
    F: FnOnce() -> io::Result<()> + Send + 'static,
{
    let (done, finished) = tokio::sync::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("pixy-stdout-flush".into())
        .spawn(move || {
            let _ = done.send(flush());
        });
    if spawned.is_ok() {
        let _ = tokio::time::timeout(STDOUT_FLUSH_TIMEOUT, finished).await;
    }
}

/// Wait until stdout has written everything queued before this call, for at most one second.
pub async fn flush_stdout() {
    flush_with(|| {
        use std::io::Write;
        io::stdout().flush()
    })
    .await;
}
