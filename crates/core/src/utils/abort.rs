use std::future::Future;

use pixy_ai::auth::types::{AuthError, AuthErrorKind, AuthResultValue};
use tokio_util::sync::CancellationToken;

pub(crate) fn cancelled() -> AuthError {
    AuthError::new(AuthErrorKind::Cancelled, "Login cancelled")
}

pub(crate) fn check_signal(signal: Option<&CancellationToken>) -> AuthResultValue<()> {
    if signal.is_some_and(CancellationToken::is_cancelled) {
        return Err(cancelled());
    }
    Ok(())
}

pub(crate) async fn race_with_abort_signal<T>(
    operation: impl Future<Output = AuthResultValue<T>>,
    signal: Option<&CancellationToken>,
) -> AuthResultValue<T> {
    match signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => Err(cancelled()),
            result = operation => result,
        },
        None => operation.await,
    }
}
