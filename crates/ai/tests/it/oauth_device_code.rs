use std::{collections::VecDeque, sync::Mutex, time::Duration};

use pixy_ai::auth::{
    oauth::device_code::{
        OAuthDeviceCodePollOptions, OAuthDeviceCodePollResult, poll_oauth_device_code_flow,
    },
    types::{AuthError, AuthErrorKind, AuthResultValue},
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

type Reply = OAuthDeviceCodePollResult<&'static str>;

async fn run(
    interval: Option<f64>,
    expires: Option<f64>,
    wait_before_first_poll: bool,
    replies: Vec<Reply>,
    signal: &CancellationToken,
) -> (AuthResultValue<&'static str>, Vec<Duration>) {
    let start = Instant::now();
    let replies = Mutex::new(VecDeque::from(replies));
    let offsets = Mutex::new(Vec::new());
    let result = poll_oauth_device_code_flow(OAuthDeviceCodePollOptions {
        interval_seconds: interval,
        expires_in_seconds: expires,
        wait_before_first_poll,
        signal,
        poll: || async {
            offsets.lock().unwrap().push(Instant::now() - start);
            replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| AuthError::new(AuthErrorKind::OAuth, "Unexpected extra poll"))
        },
    })
    .await;
    (result, offsets.into_inner().unwrap())
}

fn seconds(values: &[u64]) -> Vec<Duration> {
    values
        .iter()
        .map(|value| Duration::from_secs(*value))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn polls_immediately_and_returns_the_completed_value() {
    let (result, offsets) = run(
        Some(2.0),
        Some(30.0),
        false,
        vec![
            OAuthDeviceCodePollResult::Pending,
            OAuthDeviceCodePollResult::Complete("token"),
        ],
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(result.unwrap(), "token");
    assert_eq!(offsets, seconds(&[0, 2]));
}

#[tokio::test(start_paused = true)]
async fn can_wait_before_the_first_poll() {
    let (result, offsets) = run(
        Some(2.0),
        Some(30.0),
        true,
        vec![OAuthDeviceCodePollResult::Complete("token")],
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(result.unwrap(), "token");
    assert_eq!(offsets, seconds(&[2]));
}

#[tokio::test(start_paused = true)]
async fn increases_the_interval_by_five_seconds_after_slow_down_without_a_server_interval() {
    let (result, offsets) = run(
        Some(2.0),
        Some(900.0),
        false,
        vec![
            OAuthDeviceCodePollResult::SlowDown {
                interval_seconds: None,
            },
            OAuthDeviceCodePollResult::Complete("token"),
        ],
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(result.unwrap(), "token");
    assert_eq!(offsets, seconds(&[0, 7]));
}

#[tokio::test(start_paused = true)]
async fn honors_a_server_provided_slow_down_interval() {
    let (result, offsets) = run(
        Some(2.0),
        Some(900.0),
        false,
        vec![
            OAuthDeviceCodePollResult::SlowDown {
                interval_seconds: Some(30.0),
            },
            OAuthDeviceCodePollResult::Complete("token"),
        ],
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(result.unwrap(), "token");
    assert_eq!(offsets, seconds(&[0, 30]));
}

#[tokio::test(start_paused = true)]
async fn cancels_an_in_flight_wait() {
    let signal = CancellationToken::new();
    let replies = (0..10)
        .map(|_| OAuthDeviceCodePollResult::Pending)
        .collect();
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        signal.cancel();
    };
    let ((result, _), ()) =
        tokio::join!(run(Some(5.0), Some(30.0), false, replies, &signal), cancel);
    let error = result.expect_err("the wait was cancelled");
    assert_eq!(error.kind, AuthErrorKind::Cancelled);
    assert_eq!(error.message, "Login cancelled");
}
