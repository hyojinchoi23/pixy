use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::auth::{
    helpers::cancelable,
    types::{AuthError, AuthResultValue, check_cancelled},
};

const TIMEOUT_MESSAGE: &str = "Device flow timed out";
const SLOW_DOWN_TIMEOUT_MESSAGE: &str = "Device flow timed out after one or more slow_down responses. This is often caused by clock drift in WSL or VM environments. Please sync or restart the VM clock and try again.";
const MINIMUM_INTERVAL_MS: u64 = 1000;
const DEFAULT_POLL_INTERVAL_SECONDS: f64 = 5.0;
const SLOW_DOWN_INTERVAL_INCREMENT_MS: u64 = 5000;

pub enum OAuthDeviceCodePollResult<T> {
    Pending,
    SlowDown { interval_seconds: Option<f64> },
    Failed { message: String },
    Complete(T),
}

pub struct OAuthDeviceCodePollOptions<'a, F> {
    pub interval_seconds: Option<f64>,
    pub expires_in_seconds: Option<f64>,
    pub wait_before_first_poll: bool,
    pub poll: F,
    pub signal: &'a CancellationToken,
}

pub async fn abortable_sleep(
    duration: Duration,
    signal: &CancellationToken,
) -> AuthResultValue<()> {
    cancelable(signal, async {
        tokio::time::sleep(duration).await;
        Ok(())
    })
    .await
}

fn interval_millis(seconds: f64) -> u64 {
    MINIMUM_INTERVAL_MS.max((seconds * 1000.0).floor() as u64)
}

pub async fn poll_oauth_device_code_flow<T, F, Fut>(
    mut options: OAuthDeviceCodePollOptions<'_, F>,
) -> AuthResultValue<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = AuthResultValue<OAuthDeviceCodePollResult<T>>>,
{
    let deadline = options.expires_in_seconds.and_then(|seconds| {
        let seconds = if seconds.is_nan() {
            0.0
        } else {
            seconds.max(0.0)
        };
        Duration::try_from_secs_f64(seconds)
            .ok()
            .and_then(|duration| Instant::now().checked_add(duration))
    });
    let remaining = || deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
    let mut interval_ms = interval_millis(
        options
            .interval_seconds
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECONDS),
    );
    let mut slow_down_responses = 0u32;
    if options.wait_before_first_poll {
        let wait = Duration::from_millis(interval_ms);
        let wait = remaining().map_or(wait, |left| wait.min(left));
        if !wait.is_zero() {
            abortable_sleep(wait, options.signal).await?;
        }
    }
    while remaining().is_none_or(|left| !left.is_zero()) {
        check_cancelled(options.signal)?;
        match (options.poll)().await? {
            OAuthDeviceCodePollResult::Complete(value) => return Ok(value),
            OAuthDeviceCodePollResult::Failed { message } => {
                return Err(AuthError::oauth(message));
            }
            OAuthDeviceCodePollResult::SlowDown { interval_seconds } => {
                slow_down_responses += 1;
                interval_ms = match interval_seconds {
                    Some(seconds) if seconds.is_finite() && seconds > 0.0 => {
                        interval_millis(seconds)
                    }
                    _ => MINIMUM_INTERVAL_MS
                        .max(interval_ms.saturating_add(SLOW_DOWN_INTERVAL_INCREMENT_MS)),
                };
            }
            OAuthDeviceCodePollResult::Pending => {}
        }
        let wait = Duration::from_millis(interval_ms);
        let wait = match remaining() {
            Some(left) if left.is_zero() => break,
            Some(left) => wait.min(left),
            None => wait,
        };
        abortable_sleep(wait, options.signal).await?;
    }
    Err(AuthError::oauth(if slow_down_responses > 0 {
        SLOW_DOWN_TIMEOUT_MESSAGE
    } else {
        TIMEOUT_MESSAGE
    }))
}
