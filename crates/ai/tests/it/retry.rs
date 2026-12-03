use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, faux_assistant_message},
    types::{AssistantContent, AssistantMessage, StopReason, StreamError},
    utils::retry::{
        RetryCallbacks, RetryPolicy, is_retryable_assistant_error, retry_assistant_call,
        retry_delay_ms,
    },
};
use tokio_util::sync::CancellationToken;

fn error_message(text: &str) -> AssistantMessage {
    faux_assistant_message(
        "",
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Error),
            error_message: Some(text.to_owned()),
            ..Default::default()
        },
    )
}

fn retryable(text: &str) -> bool {
    is_retryable_assistant_error(&error_message(text))
}

fn assert_all_retryable(messages: &[&str]) {
    for message in messages {
        assert!(retryable(message), "expected retryable: {message}");
    }
}

fn assert_none_retryable(messages: &[&str]) {
    for message in messages {
        assert!(!retryable(message), "expected not retryable: {message}");
    }
}

const OPENAI_EXPLICIT_RETRY: &str = "An error occurred while processing your request. You can retry your request, or contact us through our help center at help.openai.com if the error persists. Please include the request ID req_******** in your message.";
const BEDROCK_EXPLICIT_RETRY: &str = r#"{"message":"The system encountered an unexpected error during processing. Try your request again."}"#;
const NVIDIA_NIM_RESOURCE_EXHAUSTED: &str =
    "ResourceExhausted: Worker local total request limit reached (288/48)";
const BUN_FETCH_SOCKET_CLOSED: &str = "The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()";
const OPENAI_RESPONSES_EARLY_EOF: &str =
    "OpenAI Responses stream ended before a terminal response event";
const WRAPPED_DNS_LOOKUP_ERROR: &str = "The pending stream has been canceled (caused by: getaddrinfo ENOTFOUND bedrock-runtime.us-east-1.amazonaws.com)";
const AZURE_PEAK_LOAD_ERROR: &str = "The system is currently experiencing high demand and cannot process your request. Your request exceeds the maximum usage size allowed during peak load. For improved capacity reliability, consider switching to Provisioned Throughput.";
const CODEX_CONNECTION_LIMIT_ERROR: &str = "Codex error: Responses websocket connection limit reached (60 minutes). Create a new websocket connection to continue.";

#[test]
fn matches_the_codex_websocket_connection_lifetime_limit() {
    assert_all_retryable(&[
        CODEX_CONNECTION_LIMIT_ERROR,
        "Codex error: websocket_connection_limit_reached",
    ]);
}

#[test]
fn does_not_match_a_generic_connection_limit() {
    assert_none_retryable(&["connection limit reached"]);
}

#[test]
fn matches_explicit_provider_retry_guidance() {
    assert_all_retryable(&[
        OPENAI_EXPLICIT_RETRY,
        BEDROCK_EXPLICIT_RETRY,
        NVIDIA_NIM_RESOURCE_EXHAUSTED,
    ]);
}

#[test]
fn matches_bun_fetch_socket_drop_wording() {
    assert_all_retryable(&[BUN_FETCH_SOCKET_CLOSED]);
}

#[test]
fn matches_upstream_request_buffer_exhaustion_wording() {
    assert_all_retryable(&["Error: exceeded request buffer limit while retrying upstream"]);
}

#[test]
fn matches_dns_transport_failure_wording() {
    assert_all_retryable(&[
        WRAPPED_DNS_LOOKUP_ERROR,
        "connect ENOTFOUND api.example.com",
        "EAI_AGAIN api.example.com",
        "getaddrinfo failed for api.example.com",
    ]);
}

#[test]
fn matches_node_socket_error_codes() {
    assert_all_retryable(&[
        "read ECONNRESET",
        "connect ETIMEDOUT 140.82.113.3:443",
        "write EPIPE",
        "connect ECONNREFUSED 127.0.0.1:443",
        "ECONNABORTED",
        "Connection reset by peer",
    ]);
}

#[test]
fn does_not_match_socket_error_codes_inside_longer_identifiers() {
    assert_none_retryable(&[
        "Invalid value EXECONNRESET",
        "Unknown field ETIMEDOUTX",
        "Invalid key ERR_EPIPE_ID",
    ]);
}

#[test]
fn matches_http2_pending_stream_cancellation() {
    assert_all_retryable(&[
        "The pending stream has been canceled",
        "The pending stream has been canceled (caused by: socket closed)",
    ]);
}

#[test]
fn matches_service_unavailable_wording() {
    assert_all_retryable(&[
        "The service is temporarily unavailable. Please retry later.",
        "Service unavailable: The service is temporarily unavailable.",
    ]);
}

#[test]
fn matches_node_fetch_request_failure_wording() {
    assert_all_retryable(&[
        "request to https://oauth2.googleapis.com/token failed, reason:",
        "request to https://oauth2.googleapis.com/token failed, reason: connect ECONNREFUSED 127.0.0.1:9",
    ]);
}

#[test]
fn matches_gateway_upstream_failure_wording() {
    assert_all_retryable(&[
        "unknown: Unable to forward upstream stream",
        "upstream_error: Upstream request failed",
        "upstream_stream_read_error: Upstream response stream was interrupted",
        "Upstream HTTP/2 stream failed",
        "upstream_error: upstream SSE stream failed",
    ]);
}

#[test]
fn matches_gateway_wording_for_a_stream_cut_short_mid_reply() {
    assert_all_retryable(&[
        "Claude Code's stream from Anthropic was cut short after the reply had begun",
    ]);
}

#[test]
fn matches_gateway_provider_failure_wording() {
    assert_all_retryable(&[
        "The provider is temporarily unavailable. Retry shortly.",
        "The upstream provider is temporarily unavailable. Try again shortly.",
        "The provider ended the response before it was complete.",
        "The connection to the provider was reset. Retry shortly.",
        "The provider reported a failure while generating the response.",
    ]);
}

#[test]
fn does_not_match_lasting_provider_unavailable_wording() {
    assert_none_retryable(&[
        "Provider unavailable for this model",
        "The provider is unavailable in your region",
    ]);
}

#[test]
fn matches_gateway_wording_for_a_closed_connection() {
    assert_all_retryable(&[
        r#"{"type":"error","error":{"type":"api_error","message":"Connection closed."}}"#,
    ]);
}

#[test]
fn matches_request_rate_throttle_wording() {
    assert_all_retryable(&[
        "Your request rate increased too quickly",
        "Request rate increased too quickly. To ensure system stability, please adjust your client logic to scale requests more smoothly over time.",
    ]);
}

#[test]
fn matches_openai_responses_streams_that_end_before_terminal_events() {
    assert_all_retryable(&[OPENAI_RESPONSES_EARLY_EOF]);
}

#[test]
fn matches_azure_peak_load_capacity_errors() {
    assert_all_retryable(&[AZURE_PEAK_LOAD_ERROR]);
}

#[test]
fn keeps_provider_limit_errors_non_retryable() {
    assert_none_retryable(&["429 quota exceeded"]);
}

#[test]
fn keeps_the_chatgpt_subscription_usage_limit_non_retryable() {
    assert_none_retryable(&[
        r#"OpenAI API error (429): {"code":"subscription_sharing_usage_limit_exceeded","message":"Usage limit reached."}"#,
    ]);
}

#[test]
fn keeps_the_chatgpt_business_workspace_usage_limit_non_retryable() {
    assert_none_retryable(&[
        r#"OpenAI API error (429): {"code":"subscription_sharing_workplace_individual_usage_limit_exceeded","message":"Usage limit reached."}"#,
    ]);
}

#[test]
fn retries_temporary_chatgpt_subscription_errors() {
    assert_all_retryable(&[
        "subscription_sharing_usage_unavailable: Usage cannot be checked.",
        "subscription_sharing_user_unavailable: User cannot be loaded.",
    ]);
}

#[test]
fn classifies_assistant_error_messages() {
    assert_all_retryable(&[
        "overloaded_error",
        "520 status code (no body)",
        "524 status code (no body)",
        "525 <!DOCTYPE html><title>SSL handshake failed</title>",
    ]);
    assert!(!is_retryable_assistant_error(&faux_assistant_message(
        "not an error",
        FauxAssistantMessageOptions::default()
    )));
}

#[test]
fn does_not_match_status_codes_inside_ids_or_longer_numbers() {
    assert_none_retryable(&[
        r#"401 {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"},"request_id":"req_011CU503xyz"}"#,
        "400 image exceeds 5 MB maximum: 5316784 bytes > 5242880 bytes",
    ]);
}

#[test]
fn retries_temporary_provider_failures() {
    assert_all_retryable(&[
        "Unable to process request. Repeat the request later.",
        "waited 73.4s in queue, reaching this model's admission ceiling of 60s; retry after the hinted delay",
        r#"{"type":"error","error":{"details":null,"type":"api_error","message":"Unable to complete this request right now. Please try again."},"request_id":"req_011CgfE1bTgPTDsor4TsApFv"}"#,
        "Provider finish_reason: error",
        "Provider stopped with: MALFORMED_RESPONSE",
        "Provider returned an empty response",
        "Upstream error from Relace: The model stopped before completing the response.",
    ]);
}

#[test]
fn retries_bedrock_throttling() {
    assert_all_retryable(&[
        "Throttling error: Too many tokens, please wait before trying again.",
        "Throttling error: Too many requests, please wait before trying again.",
    ]);
}

#[test]
fn does_not_retry_listed_errors() {
    assert_none_retryable(&[
        "Validation error: unexpected Throttling error: prefix",
        "The operation was aborted",
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages: at least one message is required"}}"#,
        "Provider finish_reason: content_filter",
        "Provider stopped with: MALFORMED_FUNCTION_CALL",
        "Provider stopped with: SAFETY",
        r#"{"type":"error","error":{"type":"api_error","message":"Monthly quota exceeded"}}"#,
    ]);
}

#[test]
fn caps_agent_retry_delay() {
    assert_eq!(retry_delay_ms(2000.0, None, 6), 60000.0);
    assert_eq!(retry_delay_ms(2000.0, Some(5000.0), 5), 5000.0);
    assert_eq!(retry_delay_ms(2000.0, Some(0.0), 5), 0.0);
}

fn scripted(
    responses: Vec<AssistantMessage>,
) -> (
    impl Fn() -> AssistantMessage + Send + Sync,
    Arc<Mutex<usize>>,
) {
    let calls = Arc::new(Mutex::new(0usize));
    let counter = calls.clone();
    let next = move || {
        let index = {
            let mut calls = counter.lock().unwrap();
            let index = *calls;
            *calls += 1;
            index
        };
        responses[index.min(responses.len() - 1)].clone()
    };
    (next, calls)
}

async fn run(
    next: &(dyn Fn() -> AssistantMessage + Send + Sync),
    policy: Option<&RetryPolicy>,
    signal: Option<&CancellationToken>,
    callbacks: &RetryCallbacks,
) -> AssistantMessage {
    let produce = || -> BoxFuture<'_, Result<AssistantMessage, StreamError>> {
        let message = next();
        Box::pin(async move { Ok(message) })
    };
    retry_assistant_call(&produce, policy, signal, callbacks)
        .await
        .unwrap()
}

fn ok(text: &str) -> AssistantMessage {
    faux_assistant_message(text, FauxAssistantMessageOptions::default())
}

fn aborted() -> AssistantMessage {
    faux_assistant_message(
        "",
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Aborted),
            ..Default::default()
        },
    )
}

const DISABLED: RetryPolicy = RetryPolicy {
    enabled: false,
    max_retries: 3.0,
    base_delay_ms: 0.0,
    max_agent_delay_ms: None,
};
const ENABLED: RetryPolicy = RetryPolicy {
    enabled: true,
    max_retries: 3.0,
    base_delay_ms: 0.0,
    max_agent_delay_ms: None,
};

type Scheduled = (u32, u32, u64, String);
type Finished = (bool, u32, Option<String>);

#[derive(Clone, Default)]
struct Recorder {
    scheduled: Arc<Mutex<Vec<Scheduled>>>,
    finished: Arc<Mutex<Vec<Finished>>>,
    events: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    fn callbacks(&self) -> RetryCallbacks {
        let scheduled = self.scheduled.clone();
        let events_scheduled = self.events.clone();
        let finished = self.finished.clone();
        let events_started = self.events.clone();
        RetryCallbacks {
            on_retry_scheduled: Some(Arc::new(move |attempt, max, delay, message| {
                scheduled
                    .lock()
                    .unwrap()
                    .push((attempt, max, delay, message.to_owned()));
                events_scheduled
                    .lock()
                    .unwrap()
                    .push(format!("retry:{attempt}"));
            })),
            on_retry_attempt_start: Some(Arc::new(move || {
                events_started
                    .lock()
                    .unwrap()
                    .push("attempt-start".to_owned());
            })),
            on_retry_finished: Some(Arc::new(move |success, attempt, error| {
                finished
                    .lock()
                    .unwrap()
                    .push((success, attempt, error.map(str::to_owned)));
            })),
        }
    }
}

fn text_of(message: &AssistantMessage) -> Vec<String> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn returns_a_successful_response_immediately_without_retrying() {
    let (produce, calls) = scripted(vec![ok("ok")]);
    let response = run(&produce, Some(&ENABLED), None, &RetryCallbacks::default()).await;
    assert_eq!(text_of(&response), ["ok"]);
    assert_eq!(*calls.lock().unwrap(), 1);
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_an_aborted_message() {
    let (produce, calls) = scripted(vec![aborted()]);
    let recorder = Recorder::default();
    let response = run(&produce, Some(&ENABLED), None, &recorder.callbacks()).await;
    assert_eq!(response.stop_reason, StopReason::Aborted);
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(recorder.scheduled.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_a_non_retryable_error_quota_billing() {
    let (produce, calls) = scripted(vec![error_message("insufficient_quota")]);
    let recorder = Recorder::default();
    let response = run(&produce, Some(&ENABLED), None, &recorder.callbacks()).await;
    assert_eq!(response.stop_reason, StopReason::Error);
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(recorder.scheduled.lock().unwrap().is_empty());
    assert!(recorder.finished.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn retries_a_transient_error_up_to_max_retries_then_returns_the_final_error() {
    let (produce, calls) = scripted(vec![error_message("terminated")]);
    let recorder = Recorder::default();
    let response = run(&produce, Some(&ENABLED), None, &recorder.callbacks()).await;
    assert_eq!(response.stop_reason, StopReason::Error);
    assert_eq!(*calls.lock().unwrap(), 4);
    assert_eq!(recorder.scheduled.lock().unwrap().len(), 3);
    assert_eq!(
        *recorder.finished.lock().unwrap(),
        [(false, 3, Some("terminated".to_owned()))]
    );
}

#[tokio::test(start_paused = true)]
async fn reports_capped_retry_delays() {
    let mut responses = vec![error_message("terminated"); 4];
    responses.push(ok("recovered"));
    let (produce, _) = scripted(responses);
    let policy = RetryPolicy {
        enabled: true,
        max_retries: 4.0,
        base_delay_ms: 10.0,
        max_agent_delay_ms: Some(15.0),
    };
    let recorder = Recorder::default();

    run(&produce, Some(&policy), None, &recorder.callbacks()).await;

    let delays: Vec<u64> = recorder
        .scheduled
        .lock()
        .unwrap()
        .iter()
        .map(|entry| entry.2)
        .collect();
    assert_eq!(delays, [10, 15, 15, 15]);
}

#[tokio::test(start_paused = true)]
async fn stops_retrying_once_a_call_succeeds_and_removes_backoff_abort_listeners() {
    let signal = CancellationToken::new();
    let mut responses = vec![error_message("terminated"); 3];
    responses.push(ok("recovered"));
    let (produce, calls) = scripted(responses);
    let recorder = Recorder::default();

    let response = run(
        &produce,
        Some(&ENABLED),
        Some(&signal),
        &recorder.callbacks(),
    )
    .await;

    assert_eq!(text_of(&response), ["recovered"]);
    assert_eq!(*calls.lock().unwrap(), 4);
    assert_eq!(*recorder.finished.lock().unwrap(), [(true, 3, None)]);
    assert!(!signal.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn reports_an_aborted_retried_call_as_unsuccessful() {
    let (produce, calls) = scripted(vec![error_message("terminated"), aborted()]);
    let recorder = Recorder::default();

    let response = run(&produce, Some(&ENABLED), None, &recorder.callbacks()).await;

    assert_eq!(response.stop_reason, StopReason::Aborted);
    assert_eq!(*calls.lock().unwrap(), 2);
    assert_eq!(*recorder.finished.lock().unwrap(), [(false, 1, None)]);
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_when_policy_is_disabled() {
    let (produce, calls) = scripted(vec![error_message("terminated")]);
    let recorder = Recorder::default();
    let response = run(&produce, Some(&DISABLED), None, &recorder.callbacks()).await;
    assert_eq!(response.stop_reason, StopReason::Error);
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(recorder.scheduled.lock().unwrap().is_empty());
    assert!(recorder.finished.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn emits_on_retry_attempt_start_after_backoff_before_each_retried_call() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let produced = events.clone();
    let count = Arc::new(Mutex::new(0usize));
    let produce = move || {
        let mut count = count.lock().unwrap();
        produced.lock().unwrap().push(format!("produce:{}", *count));
        *count += 1;
        if *count < 3 {
            error_message("terminated")
        } else {
            ok("recovered")
        }
    };
    let recorder = Recorder {
        events: events.clone(),
        ..Default::default()
    };

    let response = run(&produce, Some(&ENABLED), None, &recorder.callbacks()).await;

    assert_eq!(text_of(&response), ["recovered"]);
    assert_eq!(recorder.scheduled.lock().unwrap().len(), 2);
    assert_eq!(
        *events.lock().unwrap(),
        [
            "produce:0",
            "retry:1",
            "attempt-start",
            "produce:1",
            "retry:2",
            "attempt-start",
            "produce:2"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn aborts_backoff_sleep_via_signal_returns_an_aborted_message_and_emits_on_retry_finished_false()
 {
    let signal = CancellationToken::new();
    let (produce, calls) = scripted(vec![error_message("terminated")]);
    let policy = RetryPolicy {
        enabled: true,
        max_retries: 5.0,
        base_delay_ms: 10_000.0,
        max_agent_delay_ms: None,
    };
    let recorder = Recorder::default();
    let callbacks = recorder.callbacks();
    let canceller = signal.clone();

    let call = run(&produce, Some(&policy), Some(&signal), &callbacks);
    let abort = async {
        tokio::task::yield_now().await;
        canceller.cancel();
    };
    let (response, ()) = tokio::join!(call, abort);
    assert_eq!(response.stop_reason, StopReason::Aborted);
    assert!(response.error_message.is_none());
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(
        *recorder.finished.lock().unwrap(),
        [(false, 1, Some("terminated".to_owned()))]
    );
}
