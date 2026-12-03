use std::time::Duration;

use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Aborted")]
pub struct Aborted;

/// Sleep helper that respects an abort signal.
pub async fn sleep(duration: Duration, signal: Option<&CancellationToken>) -> Result<(), Aborted> {
    if signal.is_some_and(CancellationToken::is_cancelled) {
        return Err(Aborted);
    }
    match signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => Err(Aborted),
            () = tokio::time::sleep(duration) => Ok(()),
        },
        None => {
            tokio::time::sleep(duration).await;
            Ok(())
        }
    }
}
