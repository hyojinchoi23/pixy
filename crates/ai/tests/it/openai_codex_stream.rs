use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use pixy_ai::{
    api::openai_codex_responses::{self, OpenAICodexResponsesOptions},
    types::{AssistantMessageEvent, StopReason, StreamError, StreamHooks},
    utils::{
        event_stream::now_ms,
        http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
        retry::is_retryable_assistant_error,
    },
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    completions_support::{Outcome, assert_subset},
    provider_support::{Capture, Reply, Script, collect, context, message, model, wire},
};

fn token(account: &str) -> String {
    let payload = STANDARD.encode(
        json!({"https://api.openai.com/auth": {"chatgpt_account_id": account}}).to_string(),
    );
    format!("aaa.{payload}.bbb")
}

fn codex_model(id: &str, compat: Value, level_map: Value) -> pixy_ai::types::Model {
    let mut value = json!({
        "id": id, "name": id, "api": "openai-codex-responses", "provider": "openai-codex",
        "baseUrl": "https://chatgpt.com/backend-api", "reasoning": true,
        "contextWindow": 400000, "maxTokens": 128000,
    });
    if !compat.is_null() {
        value["compat"] = compat;
    }
    if !level_map.is_null() {
        value["thinkingLevelMap"] = level_map;
    }
    model(value)
}

fn default_model() -> pixy_ai::types::Model {
    codex_model("gpt-5.1-codex", Value::Null, Value::Null)
}

fn sse_payload(
    status: &str,
    include_done: bool,
    end_turn: Option<bool>,
    service_tier: Option<&str>,
    tokens: i64,
) -> String {
    let terminal_type = if status == "incomplete" {
        "response.incomplete"
    } else {
        "response.completed"
    };
    let mut response = json!({
        "status": status,
        "incomplete_details": if status == "incomplete" { json!({"reason": "max_output_tokens"}) } else { Value::Null },
        "usage": {"input_tokens": tokens, "output_tokens": if tokens == 5 { 3 } else { tokens }, "total_tokens": if tokens == 5 { 8 } else { tokens * 2 },
            "input_tokens_details": {"cached_tokens": 0}},
    });
    if let Some(end_turn) = end_turn {
        response["end_turn"] = json!(end_turn);
    }
    if let Some(tier) = service_tier {
        response["service_tier"] = json!(tier);
    }
    let events = [
        json!({"type": "response.output_item.added", "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": []}}),
        json!({"type": "response.content_part.added", "part": {"type": "output_text", "text": ""}}),
        json!({"type": "response.output_text.delta", "delta": "Hello"}),
        json!({"type": "response.output_item.done", "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "content": [{"type": "output_text", "text": "Hello"}]}}),
        json!({"type": terminal_type, "response": response}),
    ];
    let mut text: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    if include_done {
        text.push_str("data: [DONE]\n\n");
    }
    text
}

fn ok_sse() -> String {
    sse_payload("completed", false, None, None, 5)
}

fn hello() -> pixy_ai::types::TranscriptContext {
    pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "You are a helpful assistant.",
            "messages": [{"role": "user", "content": "Say hello", "timestamp": 1}],
        }))
        .expect("context"),
    )
}

struct Run {
    outcome: Outcome,
}

async fn run_with(
    model: &pixy_ai::types::Model,
    context: pixy_ai::types::TranscriptContext,
    options: Value,
    fetch: Arc<dyn Fetch>,
    script: Option<Arc<Script>>,
    simple: bool,
) -> Run {
    let capture = Arc::new(Capture::default());
    let mut value = json!({"apiKey": token("acc_test"), "transport": "sse"});
    for (key, item) in options.as_object().into_iter().flatten() {
        value[key] = item.clone();
    }
    let model = Arc::new(model.clone());
    let stream = if simple {
        let mut options: pixy_ai::types::SimpleStreamOptions =
            serde_json::from_value(value).expect("options");
        options.stream.fetch = Some(fetch);
        options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
        openai_codex_responses::stream_simple(model, context, options).expect("stream")
    } else {
        let mut options: OpenAICodexResponsesOptions =
            serde_json::from_value(value).expect("options");
        options.stream.fetch = Some(fetch);
        options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
        openai_codex_responses::stream(model, context, options)
    };
    let (events, result) = collect(stream).await;
    let captures = script.is_some();
    let requests = script.map(|script| script.requests()).unwrap_or_default();
    let payload = capture
        .payloads
        .lock()
        .expect("payloads")
        .last()
        .cloned()
        .unwrap_or(Value::Null);
    let provider_events = capture.events.lock().expect("events").clone();
    Run {
        outcome: Outcome {
            payload,
            request: if captures {
                Some(
                    requests
                        .last()
                        .cloned()
                        .expect("the script captured no request"),
                )
            } else {
                None
            },
            requests,
            events,
            message: wire(&result),
            provider_events,
        },
    }
}

async fn run(
    model: &pixy_ai::types::Model,
    context: pixy_ai::types::TranscriptContext,
    options: Value,
    reply: impl Fn() -> Reply + Send + Sync + 'static,
) -> Outcome {
    let script = Script::constant(reply);
    run_with(model, context, options, script.clone(), Some(script), false)
        .await
        .outcome
}

fn sse_reply(text: String) -> impl Fn() -> Reply + Send + Sync + 'static {
    move || Reply::sse(text.clone())
}

fn text_of(message: &Value) -> Option<&str> {
    message["content"]
        .as_array()?
        .iter()
        .find(|block| block["type"] == "text")?["text"]
        .as_str()
}

struct OpenBody(String);

impl Fetch for OpenBody {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        let chunk = Bytes::from(self.0.clone());
        async move {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers: HttpHeaders::from([(
                        "content-type".into(),
                        "text/event-stream".into(),
                    )]),
                },
                body: Some(Box::pin(
                    stream::once(async move { Ok(chunk) }).chain(stream::pending()),
                )),
            })
        }
        .boxed()
    }
}

struct HangingFetch(Mutex<usize>);

impl Fetch for HangingFetch {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        *self.0.lock().expect("calls") += 1;
        futures::future::pending().boxed()
    }
}

#[tokio::test]
async fn streams_sse_responses_and_forwards_raw_provider_events() {
    let outcome = run(&default_model(), hello(), json!({}), sse_reply(ok_sse())).await;
    let headers = &outcome.request().headers;
    assert_eq!(
        headers["authorization"],
        format!("Bearer {}", token("acc_test"))
    );
    assert_eq!(headers["chatgpt-account-id"], "acc_test");
    assert_eq!(headers["openai-beta"], "responses=experimental");
    assert_eq!(
        headers["originator"],
        pixy_identity::PROVIDER_DEFAULT_ORIGINATOR
    );
    assert!(headers["user-agent"].starts_with(pixy_identity::PROVIDER_USER_AGENT_VERSION_PREFIX));
    assert_eq!(headers["accept"], "text/event-stream");
    assert!(!headers.contains_key("x-api-key"));
    assert_eq!(
        outcome.request().url,
        "https://chatgpt.com/backend-api/codex/responses"
    );
    let kinds: Vec<Value> = outcome
        .events
        .iter()
        .map(|event| serde_json::to_value(event).expect("event")["type"].clone())
        .collect();
    assert!(kinds.contains(&json!("text_delta")));
    assert!(matches!(
        outcome.events.last(),
        Some(AssistantMessageEvent::Done { .. })
    ));
    assert_eq!(text_of(&outcome.message), Some("Hello"));
    let types: Vec<&str> = outcome
        .provider_events
        .iter()
        .map(|event| event["type"].as_str().expect("type"))
        .collect();
    assert_eq!(
        types,
        [
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_item.done",
            "response.completed",
        ]
    );
}

#[tokio::test]
async fn processes_a_terminal_sse_event_without_a_trailing_blank_line() {
    let text = ok_sse().trim_end().to_owned();
    let outcome = run(&default_model(), hello(), json!({}), sse_reply(text)).await;
    assert_eq!(outcome.message["stopReason"], "stop");
    assert_eq!(text_of(&outcome.message), Some("Hello"));
}

#[tokio::test]
async fn completes_after_response_completed_even_when_the_sse_body_stays_open() {
    let fetch: Arc<dyn Fetch> = Arc::new(OpenBody(sse_payload(
        "completed",
        true,
        Some(false),
        None,
        5,
    )));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_with(&default_model(), hello(), json!({}), fetch, None, false),
    )
    .await
    .expect("completed in time");
    assert_eq!(text_of(&result.outcome.message), Some("Hello"));
    assert_eq!(result.outcome.message["stopReason"], "stop");
    assert_eq!(result.outcome.message["endTurn"], false);
}

#[tokio::test(start_paused = true)]
async fn removes_sse_retry_backoff_abort_listeners_after_the_retry_succeeds() {
    let signal = CancellationToken::new();
    let tasks_before = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks();
    let script = Script::new(|index, _| {
        if index < 3 {
            Reply::with_status(
                429,
                json!({"error": {"message": "rate limited"}}).to_string(),
            )
            .header("content-type", "application/json")
            .header("retry-after", "0")
        } else {
            Reply::sse(ok_sse())
        }
    });
    let capture = Arc::new(Capture::default());
    let mut options: OpenAICodexResponsesOptions = serde_json::from_value(json!({
        "apiKey": token("acc_test"), "transport": "sse", "maxRetries": 3}))
    .expect("options");
    options.stream.fetch = Some(script.clone());
    options.stream.hooks = Some(capture as Arc<dyn StreamHooks>);
    options.stream.signal = Some(signal.clone());
    let (_, result) = collect(openai_codex_responses::stream(
        Arc::new(default_model()),
        hello(),
        options,
    ))
    .await;
    assert_eq!(wire(&result)["stopReason"], "stop");
    assert_eq!(script.requests().len(), 4);
    assert!(!signal.is_cancelled());
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    let tasks_after = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks();
    assert_eq!(
        tasks_after, tasks_before,
        "a backoff waiter outlived the retry"
    );
    signal.cancel();
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(script.requests().len(), 4);
}

#[tokio::test]
async fn maps_response_incomplete_to_stop_reason_length_even_when_the_sse_body_stays_open() {
    let fetch: Arc<dyn Fetch> = Arc::new(OpenBody(sse_payload("incomplete", false, None, None, 5)));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_with(&default_model(), hello(), json!({}), fetch, None, false),
    )
    .await
    .expect("completed in time");
    assert_eq!(text_of(&result.outcome.message), Some("Hello"));
    assert_eq!(result.outcome.message["stopReason"], "length");
}

#[tokio::test]
async fn aborts_sse_fetch_after_the_configured_http_timeout_when_response_headers_do_not_arrive() {
    let fetch = Arc::new(HangingFetch(Mutex::new(0)));
    let result = run_with(
        &default_model(),
        hello(),
        json!({"timeoutMs": 10, "maxRetries": 0}),
        fetch.clone(),
        None,
        false,
    )
    .await;
    assert_eq!(*fetch.0.lock().expect("calls"), 1);
    assert_eq!(result.outcome.message["stopReason"], "error");
    assert_eq!(
        result.outcome.message["errorMessage"],
        "Codex SSE response headers timed out after 10ms"
    );
}

#[tokio::test]
async fn aborts_sse_body_reads_after_response_headers_arrive() {
    let first = format!(
        "{}{}{}",
        format_args!(
            "data: {}\n\n",
            json!({"type": "response.output_item.added", "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": []}})
        ),
        format_args!(
            "data: {}\n\n",
            json!({"type": "response.content_part.added", "part": {"type": "output_text", "text": ""}})
        ),
        format_args!(
            "data: {}\n\n",
            json!({"type": "response.output_text.delta", "delta": "one"})
        ),
    );
    let second = format!(
        "data: {}\n\n",
        json!({"type": "response.output_text.delta", "delta": "two"})
    );
    let script = Script::constant(move || {
        Reply::timed(vec![
            (Duration::ZERO, first.clone().into_bytes()),
            (Duration::from_millis(30), second.clone().into_bytes()),
            (Duration::from_millis(30), ok_sse().into_bytes()),
        ])
    });
    let signal = CancellationToken::new();
    let mut options: OpenAICodexResponsesOptions =
        serde_json::from_value(json!({"apiKey": token("acc_test"), "transport": "sse"}))
            .expect("options");
    options.stream.fetch = Some(script);
    options.stream.signal = Some(signal.clone());
    let mut stream = openai_codex_responses::stream(Arc::new(default_model()), hello(), options);
    let mut seen = Vec::new();
    while let Some(event) = stream.next().await {
        if let AssistantMessageEvent::TextDelta { delta, .. } = &event {
            seen.push(delta.clone());
            if delta == "one" {
                signal.cancel();
            }
        }
    }
    let result = wire(&stream.result().await.expect("result"));
    assert_eq!(result["stopReason"], "aborted");
    assert_eq!(result["errorMessage"], "Request was aborted");
    assert_eq!(seen, ["one"]);
}

#[tokio::test]
async fn sets_session_id_x_client_request_id_headers_and_prompt_cache_key_when_session_id_is_provided()
 {
    let outcome = run(
        &default_model(),
        hello(),
        json!({"sessionId": "test-session-123"}),
        sse_reply(ok_sse()),
    )
    .await;
    assert_eq!(outcome.header("session-id"), Some("test-session-123"));
    assert_eq!(outcome.header("session_id"), None);
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("test-session-123")
    );
    assert_eq!(
        outcome.request().body["prompt_cache_key"],
        "test-session-123"
    );
}

#[tokio::test]
async fn omits_sse_cache_affinity_when_cache_retention_is_none() {
    let outcome = run(
        &default_model(),
        hello(),
        json!({"cacheRetention": "none", "sessionId": "one-off-summary"}),
        sse_reply(ok_sse()),
    )
    .await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
    assert!(outcome.request().body.get("prompt_cache_key").is_none());
}

#[tokio::test]
async fn clamps_prompt_cache_key_to_open_ai_s_64_character_limit() {
    let outcome = run(
        &default_model(),
        hello(),
        json!({"sessionId": "x".repeat(67)}),
        sse_reply(ok_sse()),
    )
    .await;
    assert_eq!(outcome.payload["prompt_cache_key"], "x".repeat(64));
}

#[tokio::test]
async fn clamps_codex_session_id_header_to_64_characters() {
    let outcome = run(
        &default_model(),
        hello(),
        json!({"sessionId": "x".repeat(67)}),
        sse_reply(ok_sse()),
    )
    .await;
    assert_eq!(outcome.header("session-id"), Some("x".repeat(64).as_str()));
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("x".repeat(64).as_str())
    );
}

#[tokio::test]
async fn lets_model_and_caller_headers_override_originator_and_user_agent() {
    let mut value = serde_json::to_value(default_model()).expect("model");
    value["headers"] = json!({"originator": "my-app"});
    let outcome = run(
        &model(value),
        hello(),
        json!({"headers": {"user-agent": "my-app/1.0", "Authorization": "Bearer ignored"}}),
        sse_reply(ok_sse()),
    )
    .await;
    assert_eq!(outcome.header("originator"), Some("my-app"));
    assert_eq!(outcome.header("user-agent"), Some("my-app/1.0"));
    assert_eq!(
        outcome.header("authorization"),
        Some(format!("Bearer {}", token("acc_test")).as_str())
    );
}

#[tokio::test]
async fn preserves_gpt_5_5_xhigh_reasoning_effort_from_simple_options() {
    let model = codex_model("gpt-5.5", Value::Null, json!({"xhigh": "xhigh"}));
    let script = Script::constant(sse_reply(ok_sse()));
    let run = run_with(
        &model,
        hello(),
        json!({"reasoning": "xhigh"}),
        script.clone(),
        Some(script),
        true,
    )
    .await;
    assert_eq!(
        run.outcome.request().body["reasoning"],
        json!({"effort": "xhigh", "summary": "auto"})
    );
}

#[tokio::test]
async fn forwards_required_tool_choice() {
    let tool: pixy_ai::types::Tool = serde_json::from_value(json!({
        "name": "ping", "description": "Ping",
        "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
    }))
    .expect("tool");
    let ctx = context(
        vec![message(
            json!({"role": "user", "content": "Do not call ping. Respond with text instead.", "timestamp": 1}),
        )],
        vec![Arc::new(tool)],
    );
    let outcome = run(
        &default_model(),
        ctx,
        json!({"toolChoice": "required"}),
        sse_reply(ok_sse()),
    )
    .await;
    assert_eq!(outcome.request().body["tool_choice"], "required");
}

fn summarize(body: &Value) -> Vec<String> {
    body["input"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|item| {
            if item["type"] == "configuration_update" {
                format!(
                    "configuration_update:{}",
                    item["reasoning"]["effort"].as_str().unwrap_or_default()
                )
            } else {
                item["role"]
                    .as_str()
                    .or(item["type"].as_str())
                    .unwrap_or_default()
                    .to_owned()
            }
        })
        .collect()
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text, "timestamp": 1})
}

fn transcript(messages: Vec<Value>, system: Option<&str>) -> pixy_ai::types::TranscriptContext {
    let mut value = json!({"messages": messages});
    if let Some(system) = system {
        value["systemPrompt"] = json!(system);
    }
    pixy_ai::utils::transcript::normalize_context(serde_json::from_value(value).expect("context"))
}

#[tokio::test]
async fn sends_the_system_prompt_as_a_leading_developer_item_instead_of_instructions() {
    let model = codex_model("gpt-6.2-sol", Value::Null, Value::Null);
    let with_system = run(
        &model,
        transcript(vec![user("Say hello")], Some("Be terse.")),
        json!({}),
        sse_reply(ok_sse()),
    )
    .await;
    let without = run(
        &model,
        transcript(vec![user("Say hello")], None),
        json!({}),
        sse_reply(ok_sse()),
    )
    .await;
    let item = json!({"role": "user", "content": [{"type": "input_text", "text": "Say hello"}]});
    assert!(with_system.request().body.get("instructions").is_none());
    assert_eq!(
        with_system.request().body["input"],
        json!([{"role": "developer", "content": "Be terse."}, item])
    );
    assert!(without.request().body.get("instructions").is_none());
    assert_eq!(without.request().body["input"], json!([item]));
}

#[tokio::test]
async fn reconstructs_the_initial_request_effort_and_emits_only_level_changes() {
    let model = codex_model(
        "gpt-6.2-sol",
        json!({"supportsMidConvoEffort": true}),
        Value::Null,
    );
    let script = Script::constant(sse_reply(ok_sse()));
    let mut messages: Vec<Value> = Vec::new();
    for effort in ["high", "high", "low", "low"] {
        messages.push(user("Again"));
        let run = run_with(
            &model,
            transcript(messages.clone(), None),
            json!({"reasoningEffort": effort}),
            script.clone(),
            Some(script.clone()),
            false,
        )
        .await;
        assert_eq!(run.outcome.message["providerThinkingLevel"], effort);
        messages.push(run.outcome.message.clone());
    }
    let requests = script.requests();
    for request in &requests {
        assert_eq!(
            request.body["reasoning"],
            json!({"effort": "high", "summary": "auto"})
        );
    }
    let summaries: Vec<Vec<String>> = requests
        .iter()
        .map(|request| summarize(&request.body))
        .collect();
    assert_eq!(
        summaries,
        vec![
            vec!["user"],
            vec!["user", "assistant", "user"],
            vec![
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "configuration_update:low"
            ],
            vec![
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "configuration_update:low",
                "assistant",
                "user"
            ],
        ]
    );
}

#[tokio::test]
async fn uses_only_retained_replies_from_the_requested_model_to_establish_the_baseline() {
    let model = codex_model(
        "gpt-6-sol",
        json!({"supportsMidConvoEffort": true}),
        Value::Null,
    );
    let other = codex_model(
        "gpt-6-luna",
        json!({"supportsMidConvoEffort": true}),
        Value::Null,
    );
    let script = Script::constant(sse_reply(ok_sse()));
    let first = run_with(
        &other,
        transcript(vec![user("Again")], None),
        json!({"reasoningEffort": "low"}),
        script.clone(),
        Some(script.clone()),
        false,
    )
    .await
    .outcome
    .message;
    let history = vec![user("Again"), first, user("Again")];
    let second = run_with(
        &model,
        transcript(history.clone(), None),
        json!({"reasoningEffort": "high"}),
        script.clone(),
        Some(script.clone()),
        false,
    )
    .await
    .outcome
    .message;
    let mut resumed = history.clone();
    resumed.push(second);
    resumed.push(user("Again"));
    for messages in [resumed, vec![user("Again")]] {
        run_with(
            &model,
            transcript(messages, None),
            json!({"reasoningEffort": "low"}),
            script.clone(),
            Some(script.clone()),
            false,
        )
        .await;
    }
    let efforts: Vec<Value> = script
        .requests()
        .iter()
        .map(|request| request.body["reasoning"].clone())
        .collect();
    assert_eq!(
        efforts,
        ["low", "high", "high", "low"].map(|effort| json!({"effort": effort, "summary": "auto"}))
    );
}

#[tokio::test]
async fn sends_the_off_level_an_omitted_reasoning_option_as_the_request_baseline() {
    let model = codex_model(
        "gpt-6-sol",
        json!({"supportsMidConvoEffort": true}),
        json!({"off": "none"}),
    );
    let script = Script::constant(sse_reply(ok_sse()));
    let run = run_with(
        &model,
        transcript(vec![user("Say hello")], None),
        json!({}),
        script.clone(),
        Some(script),
        true,
    )
    .await;
    assert_eq!(run.outcome.message["providerThinkingLevel"], "none");
    assert_eq!(
        run.outcome.request().body["reasoning"],
        json!({"effort": "none", "summary": "auto"})
    );
    assert_eq!(summarize(&run.outcome.request().body), ["user"]);
}

#[tokio::test]
async fn sends_thinking_levels_as_reasoning_effort_without_supports_mid_convo_effort() {
    let model = codex_model("gpt-5.6-sol", Value::Null, Value::Null);
    let outcome = run(
        &model,
        transcript(vec![user("Say hello")], None),
        json!({"reasoningEffort": "high"}),
        sse_reply(ok_sse()),
    )
    .await;
    assert!(
        outcome
            .message
            .get("providerThinkingLevel")
            .is_none_or(Value::is_null)
    );
    assert_eq!(
        outcome.request().body["reasoning"],
        json!({"effort": "high", "summary": "auto"})
    );
    assert_eq!(summarize(&outcome.request().body), ["user"]);
}

#[tokio::test]
async fn sends_max_tokens_as_max_output_tokens_unless_the_model_opts_out() {
    let ctx = || transcript(vec![user("Say hello")], None);
    let model = codex_model("gpt-6.2-sol", Value::Null, Value::Null);
    let opted_out = codex_model(
        "gpt-6.2-sol",
        json!({"supportsMaxOutputTokens": false}),
        Value::Null,
    );
    let first = Script::constant(sse_reply(ok_sse()));
    let second = Script::constant(sse_reply(ok_sse()));
    let third = Script::constant(sse_reply(ok_sse()));
    let simple = run_with(
        &model,
        ctx(),
        json!({"maxTokens": 5000}),
        first.clone(),
        Some(first),
        true,
    )
    .await;
    let plain = run_with(
        &model,
        ctx(),
        json!({"maxTokens": 4}),
        second.clone(),
        Some(second),
        false,
    )
    .await;
    let none = run_with(
        &opted_out,
        ctx(),
        json!({"maxTokens": 5000}),
        third.clone(),
        Some(third),
        false,
    )
    .await;
    assert_eq!(simple.outcome.request().body["max_output_tokens"], 5000);
    assert_eq!(plain.outcome.request().body["max_output_tokens"], 16);
    assert!(
        none.outcome
            .request()
            .body
            .get("max_output_tokens")
            .is_none()
    );
}

#[tokio::test]
async fn sets_codex_strict_mode_explicitly_and_honors_constrained_sampling() {
    let tools: Vec<Arc<pixy_ai::types::Tool>> = [
        json!({"name": "optional", "description": "Optional constrained sampling",
            "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
            "constrainedSampling": false}),
        json!({"name": "strict", "description": "Strict constrained sampling",
            "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"], "additionalProperties": false},
            "constrainedSampling": {"type": "json_schema", "strict": "prefer"}}),
    ]
    .into_iter()
    .map(|tool| Arc::new(serde_json::from_value(tool).expect("tool")))
    .collect();
    let ctx = context(
        vec![message(
            json!({"role": "user", "content": "Use a tool", "timestamp": 1}),
        )],
        tools,
    );
    let outcome = run(&default_model(), ctx, json!({}), sse_reply(ok_sse())).await;
    let tools = outcome.payload["tools"].as_array().expect("tools");
    assert_subset(
        &tools[0],
        &json!({"type": "function", "name": "optional", "strict": null}),
        "optional",
    );
    assert_subset(
        &tools[1],
        &json!({"type": "function", "name": "strict", "strict": true}),
        "strict",
    );
}

#[tokio::test]
async fn clamps_minimal_reasoning_effort_to_low() {
    for id in ["gpt-5.3-codex", "gpt-5.4", "gpt-5.5"] {
        let model = codex_model(id, Value::Null, json!({"minimal": "low"}));
        let outcome = run(
            &model,
            hello(),
            json!({"reasoningEffort": "minimal"}),
            sse_reply(ok_sse()),
        )
        .await;
        assert_eq!(
            outcome.request().body["reasoning"],
            json!({"effort": "low", "summary": "auto"}),
            "{id}"
        );
    }
}

#[tokio::test]
async fn uses_the_client_sent_service_tier_when_codex_echoes_default() {
    for (id, tier, multiplier) in [
        ("gpt-5.1-codex", "flex", 0.5),
        ("gpt-5.1-codex", "priority", 2.0),
        ("gpt-5.5", "flex", 0.5),
        ("gpt-5.5", "priority", 2.5),
    ] {
        let mut value =
            serde_json::to_value(codex_model(id, Value::Null, Value::Null)).expect("model");
        value["cost"] = json!({"input": 1, "output": 2, "cacheRead": 0, "cacheWrite": 0});
        let outcome = run(
            &model(value),
            hello(),
            json!({"serviceTier": tier}),
            sse_reply(sse_payload(
                "completed",
                false,
                None,
                Some("default"),
                1_000_000,
            )),
        )
        .await;
        let cost = &outcome.message["usage"]["cost"];
        for (key, expected) in [
            ("input", multiplier),
            ("output", 2.0 * multiplier),
            ("total", 3.0 * multiplier),
        ] {
            assert!(
                (cost[key].as_f64().expect("cost") - expected).abs() < 1e-9,
                "{id} {tier} {key}: {cost}"
            );
        }
    }
}

#[tokio::test]
async fn does_not_set_session_id_x_client_request_id_headers_when_session_id_is_not_provided() {
    let outcome = run(&default_model(), hello(), json!({}), sse_reply(ok_sse())).await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(outcome.header("session_id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
}

async fn retry_delay(headers: Vec<(&'static str, String)>) -> Duration {
    let times = Arc::new(Mutex::new(Vec::new()));
    let recorded = times.clone();
    let script = Script::new(move |index, _| {
        recorded
            .lock()
            .expect("times")
            .push(tokio::time::Instant::now());
        if index == 0 {
            let mut reply = Reply::with_status(
                429,
                json!({"error": {"code": "rate_limit_exceeded", "message": "rate limited"}})
                    .to_string(),
            )
            .header("content-type", "application/json");
            for (name, value) in &headers {
                reply = reply.header(name, value);
            }
            reply
        } else {
            Reply::sse(ok_sse())
        }
    });
    let run = run_with(
        &default_model(),
        hello(),
        json!({"maxRetries": 1}),
        script.clone(),
        Some(script),
        false,
    )
    .await;
    assert_eq!(text_of(&run.outcome.message), Some("Hello"));
    assert_eq!(run.outcome.requests.len(), 2);
    let times = times.lock().expect("times");
    times[1] - times[0]
}

#[tokio::test(start_paused = true)]
async fn uses_retry_after_ms_for_sse_retries() {
    assert_eq!(
        retry_delay(vec![("retry-after-ms", "1500".into())]).await,
        Duration::from_millis(1500)
    );
}

#[tokio::test(start_paused = true)]
async fn uses_retry_after_seconds_for_sse_retries() {
    assert_eq!(
        retry_delay(vec![("retry-after", "60".into())]).await,
        Duration::from_secs(60)
    );
}

#[tokio::test(start_paused = true)]
async fn uses_retry_after_http_date_for_sse_retries() {
    let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(45));
    let delay = retry_delay(vec![("retry-after", date)]).await;
    assert!(
        delay >= Duration::from_secs(43) && delay <= Duration::from_secs(46),
        "{delay:?}"
    );
}

#[tokio::test]
async fn fails_immediately_when_a_retry_delay_exceeds_the_limit() {
    for status in [429, 503] {
        let script = Script::constant(move || {
            Reply::with_status(
                status,
                json!({"error": {"code": "temporarily_unavailable", "message": "retry later"}})
                    .to_string(),
            )
            .header("content-type", "application/json")
            .header("retry-after", "2")
        });
        let run = run_with(
            &default_model(),
            hello(),
            json!({"maxRetries": 3, "maxRetryDelayMs": 1000}),
            script.clone(),
            Some(script),
            false,
        )
        .await;
        assert_eq!(run.outcome.message["stopReason"], "error", "{status}");
        assert_eq!(
            run.outcome.message["errorMessage"], "Server requested 2s retry delay (max: 1s)",
            "{status}"
        );
        assert_eq!(run.outcome.requests.len(), 1, "{status}");
    }
}

#[tokio::test]
async fn zstd_compresses_sse_request_bodies() {
    let large = "compress me ".repeat(400);
    for (text, large_body) in [(large.clone(), true), ("hi".to_owned(), false)] {
        let outcome = run(
            &default_model(),
            transcript(vec![user(&text)], Some("You are a helpful assistant.")),
            json!({}),
            sse_reply(ok_sse()),
        )
        .await;
        assert_eq!(outcome.header("content-encoding"), Some("zstd"));
        let bytes = outcome.request().body_bytes.clone().expect("body bytes");
        if large_body {
            let decoded: Value =
                serde_json::from_slice(&zstd::decode_all(&bytes[..]).expect("zstd")).expect("json");
            assert_eq!(decoded["input"][1]["content"][0]["text"], large);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn uses_exponential_backoff_across_repeated_sse_retries_without_retry_headers() {
    let times = Arc::new(Mutex::new(Vec::new()));
    let recorded = times.clone();
    let script = Script::new(move |index, _| {
        recorded
            .lock()
            .expect("times")
            .push(tokio::time::Instant::now());
        if index < 3 {
            Reply::with_status(
                429,
                json!({"error": {"code": "rate_limit_exceeded", "message": "rate limited"}})
                    .to_string(),
            )
            .header("content-type", "application/json")
        } else {
            Reply::sse(ok_sse())
        }
    });
    let run = run_with(
        &default_model(),
        hello(),
        json!({"maxRetries": 3}),
        script.clone(),
        Some(script),
        false,
    )
    .await;
    assert_eq!(text_of(&run.outcome.message), Some("Hello"));
    assert_eq!(run.outcome.requests.len(), 4);
    let times = times.lock().expect("times");
    let gaps: Vec<Duration> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert_eq!(
        gaps,
        [
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4)
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn reports_a_terminal_usage_limit_without_retrying() {
    let outcome = run(&default_model(), hello(), json!({"maxRetries": 2}), || {
        Reply::with_status(
            429,
            json!({"error": {
                "code": "GoUsageLimitError",
                "plan_type": "PLUS",
                "message": "Monthly usage limit reached"
            }})
            .to_string(),
        )
    })
    .await;
    assert_eq!(outcome.requests.len(), 1);
    assert_eq!(outcome.message["stopReason"], "error");
    assert_eq!(
        outcome.message["errorMessage"],
        "You have hit your ChatGPT usage limit (plus plan)."
    );
}

#[tokio::test(start_paused = true)]
async fn usage_limit_reset_minutes_preserve_agent_retry_classification() {
    for (minutes, retry) in [
        (429, true),
        (500, true),
        (501, false),
        (502, true),
        (503, true),
        (504, true),
        (520, true),
        (524, true),
        (525, true),
    ] {
        let resets_at = now_ms() / 1000 + minutes * 60;
        let script = Script::constant(move || {
            Reply::with_status(
                429,
                json!({"error": {
                    "code": "GoUsageLimitError",
                    "message": "Monthly usage limit reached",
                    "resets_at": resets_at
                }})
                .to_string(),
            )
        });
        let mut options: OpenAICodexResponsesOptions = serde_json::from_value(json!({
            "apiKey": token("acc_test"), "transport": "sse", "maxRetries": 2
        }))
        .unwrap();
        options.stream.fetch = Some(script.clone());
        let (_, result) = collect(openai_codex_responses::stream(
            Arc::new(default_model()),
            hello(),
            options,
        ))
        .await;

        assert_eq!(script.requests().len(), 1);
        result.read(|message| {
            assert_eq!(message.stop_reason, StopReason::Error);
            assert_eq!(
                message.error_message.as_deref(),
                Some(
                    format!("You have hit your ChatGPT usage limit. Try again in ~{minutes} min.")
                        .as_str()
                )
            );
            assert_eq!(is_retryable_assistant_error(message), retry, "{minutes}");
        });
    }
}

#[tokio::test(start_paused = true)]
async fn keeps_terminal_external_sse_error_text_and_request_count() {
    for (detail, expected) in [
        ("account usage limit reached", "account usage limit reached"),
        ("Request was aborted", "Request was aborted"),
    ] {
        let outcome = run(
            &default_model(),
            hello(),
            json!({"maxRetries": 2}),
            move || Reply::with_status(400, json!({"error": {"message": detail}}).to_string()),
        )
        .await;
        assert_eq!(outcome.requests.len(), 1);
        assert_eq!(outcome.message["stopReason"], "error");
        assert_eq!(outcome.message["errorMessage"], expected);
    }
}
