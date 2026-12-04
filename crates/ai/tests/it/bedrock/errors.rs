use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use futures::future::BoxFuture;
use pixy_ai::{
    session_resources::SessionResources,
    types::{Model, StreamError, StreamHooks, Tool},
    utils::http::{Fetch, HttpRequest, HttpResponse},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{error_frame, event, exception, hello, ok_script, reply, run};
use crate::provider_support::{Reply, Script, context, message, model};

const UNION_LIMIT: &str = "The model returned the following errors: Schemas contains too many parameters with union types (20 parameters with type arrays or anyOf). This causes exponential compilation cost. Reduce the number of nullable or union-typed parameters (limit: 16 parameters with unions).";
const REQUEST_ID: &str = "11111111-2222-3333-4444-555555555555";
const VALIDATION: &str = "The provided model identifier is invalid.";

fn strict_model() -> Model {
    model(json!({
        "id": "us.anthropic.claude-opus-5-5",
        "name": "Claude Opus 5.5 (US)",
        "api": "bedrock-converse-stream",
        "provider": "amazon-bedrock",
        "baseUrl": "https://bedrock-runtime.us-east-1.amazonaws.com",
        "reasoning": false,
        "input": ["text"],
        "contextWindow": 200000,
        "maxTokens": 100,
        "compat": { "supportsStrictMode": true },
    }))
}

fn tool(name: &str, strict: Option<&str>) -> Arc<Tool> {
    let mut value = json!({
        "name": name,
        "description": "Look up a value",
        "parameters": {
            "type": "object",
            "properties": {"value": {"type": "string"}, "optional": {"type": "number"}},
            "required": ["value"],
        },
    });
    if let Some(strict) = strict {
        value["constrainedSampling"] = json!({"type": "json_schema", "strict": strict});
    }
    Arc::new(serde_json::from_value(value).expect("tool"))
}

fn validation_error(text: &str) -> Reply {
    Reply::with_status(400, json!({"message": text}).to_string())
        .header("content-type", "application/json")
        .header("x-amzn-errortype", "ValidationException")
        .header("x-amzn-requestid", REQUEST_ID)
}

fn success() -> Reply {
    reply(vec![
        event("messageStart", json!({"role": "assistant"})),
        event("messageStop", json!({"stopReason": "end_turn"})),
    ])
}

struct Metadata {
    calls: Mutex<usize>,
}

impl StreamHooks for Metadata {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            *self.calls.lock().expect("calls") += 1;
            payload["requestMetadata"] = json!({"team": "a"});
            Ok(())
        })
    }
}

async fn run_tools(
    tools: Vec<Arc<Tool>>,
    script: Arc<Script>,
    hooks: Option<Arc<dyn StreamHooks>>,
    session: Option<(&str, Arc<SessionResources>)>,
) -> Value {
    let ctx = context(
        vec![message(json!({"role":"user","content":"Hello"}))],
        tools,
    );
    run(&strict_model(), ctx, script, move |options| {
        options.stream.hooks = hooks;
        if let Some((id, resources)) = session {
            options.stream.session_id = Some(id.into());
            options.stream.session_resources = Some(resources);
        }
    })
    .await
    .1
}

fn strict_flags(script: &Script) -> Vec<Vec<Value>> {
    script
        .requests()
        .iter()
        .map(|request| {
            request.body["toolConfig"]["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .map(|tool| {
                    tool["toolSpec"]
                        .get("strict")
                        .cloned()
                        .unwrap_or(Value::Null)
                })
                .collect()
        })
        .collect()
}

fn fail_first() -> Arc<Script> {
    Script::new(|attempt, _| {
        if attempt == 0 {
            validation_error(UNION_LIMIT)
        } else {
            success()
        }
    })
}

#[tokio::test]
async fn retries_a_strict_tool_limit_rejection_with_preferred_tools_non_strict_and_keeps_required_tools_strict()
 {
    let script = fail_first();
    let metadata = Arc::new(Metadata {
        calls: Mutex::new(0),
    });
    let result = run_tools(
        vec![
            tool("preferred", Some("prefer")),
            tool("required", Some("require")),
            tool("ordinary", None),
        ],
        script.clone(),
        Some(metadata.clone()),
        None,
    )
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(*metadata.calls.lock().expect("calls"), 2);
    let requests = script.requests();
    let (first, second) = (&requests[0].body, &requests[1].body);
    let first_tool = &first["toolConfig"]["tools"][0]["toolSpec"];
    assert_eq!(first_tool["strict"], true);
    assert_eq!(
        first_tool["inputSchema"]["json"]["required"],
        json!(["value", "optional"])
    );
    assert_eq!(
        first_tool["inputSchema"]["json"]["properties"]["optional"],
        json!({"anyOf": [{"type": "number"}, {"type": "null"}]})
    );
    let second_tool = &second["toolConfig"]["tools"][0]["toolSpec"];
    assert!(second_tool.get("strict").is_none());
    assert_eq!(
        second_tool["inputSchema"]["json"],
        json!({
            "type": "object",
            "properties": {"value": {"type": "string"}, "optional": {"type": "number"}},
            "required": ["value"],
        })
    );
    assert_eq!(
        second["toolConfig"]["tools"][1],
        first["toolConfig"]["tools"][1]
    );
    assert_eq!(second["toolConfig"]["tools"][1]["toolSpec"]["strict"], true);
    assert_eq!(
        second["toolConfig"]["tools"][2],
        first["toolConfig"]["tools"][2]
    );
    assert_eq!(second["requestMetadata"], json!({"team": "a"}));
    let diagnostics = result["diagnostics"].as_array().expect("diagnostics");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["type"], "bedrock_strict_tools_fallback");
    assert_eq!(diagnostics[0]["error"], json!({"message": UNION_LIMIT}));
    assert_eq!(
        diagnostics[0]["details"],
        json!({"reason": "strict_tool_limits_exceeded"})
    );
}

#[tokio::test]
async fn does_not_retry_without_preferred_strict_tools() {
    let script = Script::constant(|| validation_error(UNION_LIMIT));
    let result = run_tools(
        vec![tool("required", Some("require")), tool("ordinary", None)],
        script.clone(),
        None,
        None,
    )
    .await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        format!("Validation error: {UNION_LIMIT}")
    );
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn does_not_retry_other_validation_errors() {
    let script = Script::constant(|| validation_error("messages: field required"));
    let result = run_tools(
        vec![tool("preferred", Some("prefer"))],
        script.clone(),
        None,
        None,
    )
    .await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn retries_only_once() {
    let script = Script::constant(|| validation_error(UNION_LIMIT));
    let result = run_tools(
        vec![tool("preferred", Some("prefer"))],
        script.clone(),
        None,
        None,
    )
    .await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(script.requests().len(), 2);
}

#[tokio::test]
async fn does_not_remember_a_rejection_without_a_session() {
    let script = fail_first();
    run_tools(
        vec![tool("preferred", Some("prefer"))],
        script.clone(),
        None,
        None,
    )
    .await;
    run_tools(
        vec![tool("preferred", Some("prefer"))],
        script.clone(),
        None,
        None,
    )
    .await;
    assert_eq!(
        strict_flags(&script),
        vec![vec![json!(true)], vec![Value::Null], vec![json!(true)]]
    );
}

#[tokio::test]
async fn sends_preferred_tools_non_strict_right_away_on_later_requests_of_a_rejected_session() {
    let script = fail_first();
    let resources = Arc::new(SessionResources::default());
    let tools = || {
        vec![
            tool("preferred", Some("prefer")),
            tool("required", Some("require")),
        ]
    };
    run_tools(
        tools(),
        script.clone(),
        None,
        Some(("rejected", resources.clone())),
    )
    .await;
    let second = run_tools(
        tools(),
        script.clone(),
        None,
        Some(("rejected", resources.clone())),
    )
    .await;
    run_tools(
        tools(),
        script.clone(),
        None,
        Some(("other", resources.clone())),
    )
    .await;
    assert_eq!(second["stopReason"], "stop");
    assert!(second.get("diagnostics").is_none());
    assert_eq!(
        strict_flags(&script),
        vec![
            vec![json!(true), json!(true)],
            vec![Value::Null, json!(true)],
            vec![Value::Null, json!(true)],
            vec![json!(true), json!(true)],
        ]
    );
}

#[tokio::test]
async fn tries_strict_sampling_again_after_the_sessions_resources_are_cleaned_up() {
    let script = fail_first();
    let resources = Arc::new(SessionResources::default());
    let preferred = || vec![tool("preferred", Some("prefer"))];
    run_tools(
        preferred(),
        script.clone(),
        None,
        Some(("cleaned", resources.clone())),
    )
    .await;
    resources.cleanup_session("cleaned");
    run_tools(
        preferred(),
        script.clone(),
        None,
        Some(("cleaned", resources.clone())),
    )
    .await;
    assert_eq!(
        strict_flags(&script),
        vec![vec![json!(true)], vec![Value::Null], vec![json!(true)]]
    );
}

fn diagnostic(result: &Value) -> Option<&Value> {
    result["diagnostics"]
        .as_array()?
        .iter()
        .find(|diagnostic| diagnostic["type"] == "bedrock_response_failure")
}

async fn run_script(script: Arc<dyn Fetch>, signal: Option<CancellationToken>) -> Value {
    run(
        &super::builtin("us.anthropic.claude-opus-4-8"),
        hello(),
        script,
        move |options| {
            options.stream.signal = signal;
        },
    )
    .await
    .1
}

fn http_error(name: &str, request_id: &str, status: u16) -> Arc<Script> {
    let name = name.to_owned();
    let request_id = request_id.to_owned();
    Script::constant(move || {
        let mut reply = Reply::with_status(status, json!({"message": VALIDATION}).to_string())
            .header("x-amzn-requestid", &request_id);
        if !name.is_empty() {
            reply = reply.header("x-amzn-errortype", &name);
        }
        reply
    })
}

#[tokio::test]
async fn records_status_error_code_and_request_id_for_a_non_2xx_response() {
    let result = run_script(http_error("ValidationException", REQUEST_ID, 400), None).await;
    let diagnostic = diagnostic(&result).expect("diagnostic");
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        diagnostic["details"],
        json!({"status": 400, "errorCode": "ValidationException", "requestId": REQUEST_ID})
    );
    assert!(diagnostic.get("error").is_none());
    let mut keys: Vec<&String> = diagnostic.as_object().expect("object").keys().collect();
    keys.sort();
    assert_eq!(keys, ["details", "timestamp", "type"]);
}

#[tokio::test]
async fn leaves_error_message_untouched_so_retry_classification_is_unaffected() {
    let result = run_script(http_error("ValidationException", REQUEST_ID, 400), None).await;
    assert_eq!(
        result["errorMessage"],
        format!("Validation error: {VALIDATION}")
    );
}

#[tokio::test]
async fn reports_the_error_code_and_request_id_for_a_modeled_mid_stream_exception() {
    let script = Script::constant(|| {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            exception(
                "throttlingException",
                json!({"message": "Too many requests, please wait."}),
            ),
        ])
    });
    let result = run_script(script, None).await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        "Throttling error: Too many requests, please wait."
    );
    assert_eq!(
        diagnostic(&result).expect("diagnostic")["details"],
        json!({"errorCode": "ThrottlingException", "requestId": "req-test"})
    );
}

#[tokio::test]
async fn captures_the_error_code_for_an_unmodeled_mid_stream_error() {
    let script = Script::constant(|| {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            error_frame(
                "ModelStreamErrorException",
                "Model stream terminated unexpectedly.",
            ),
        ])
    });
    let result = run_script(script, None).await;
    assert_eq!(
        result["errorMessage"],
        "Model stream terminated unexpectedly."
    );
    assert_eq!(
        diagnostic(&result).expect("diagnostic")["details"],
        json!({"errorCode": "ModelStreamErrorException", "requestId": "req-test"})
    );
}

#[tokio::test]
async fn does_not_report_a_transport_failure_name_as_a_provider_error_code() {
    let script = Script::constant(|| {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            error_frame("TimeoutError", "Connection timed out after 1000 ms"),
        ])
    });
    let result = run_script(script, None).await;
    assert_eq!(
        diagnostic(&result).expect("diagnostic")["details"],
        json!({"requestId": "req-test"})
    );
}

struct Failing;

impl Fetch for Failing {
    fn fetch<'a>(&'a self, _: &'a HttpRequest) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async { Err(StreamError::new("socket hang up")) })
    }
}

struct Offline(AtomicUsize);

impl Fetch for Offline {
    fn fetch<'a>(&'a self, _: &'a HttpRequest) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async {
            Err(
                serde_json::from_value(json!({"name": "APIConnectionError", "message": "offline"}))
                    .expect("custom fetch error"),
            )
        })
    }
}

#[tokio::test(start_paused = true)]
async fn retries_a_custom_fetch_connection_error_up_to_three_total_attempts() {
    let fetch = Arc::new(Offline(AtomicUsize::new(0)));
    let result = run_script(fetch.clone(), None).await;

    assert_eq!(fetch.0.load(Ordering::Relaxed), 3);
    assert_eq!(result["stopReason"], "error");
    assert_eq!(result["errorMessage"], "offline");
    assert!(diagnostic(&result).is_none());
}

#[tokio::test]
async fn emits_no_diagnostic_when_the_failure_carries_no_provider_metadata() {
    let result = run_script(Arc::new(Failing), None).await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(result["errorMessage"], "socket hang up");
    assert!(diagnostic(&result).is_none());
}

#[tokio::test]
async fn emits_no_diagnostic_for_an_aborted_turn() {
    let signal = CancellationToken::new();
    signal.cancel();
    let result = run_script(
        http_error("ValidationException", REQUEST_ID, 400),
        Some(signal),
    )
    .await;
    assert_eq!(result["stopReason"], "aborted");
    assert!(diagnostic(&result).is_none());
}

#[tokio::test]
async fn drops_header_derived_values_that_exceed_the_length_bound() {
    let name = format!("{}Exception", "E".repeat(5000));
    let result = run_script(http_error(&name, &"R".repeat(5000), 400), None).await;
    assert_eq!(
        diagnostic(&result).expect("diagnostic")["details"],
        json!({"status": 400})
    );
}

#[tokio::test]
async fn omits_the_unknown_placeholder_instead_of_reporting_it_as_a_code() {
    let result = run_script(http_error("", REQUEST_ID, 403), None).await;
    assert_eq!(
        diagnostic(&result).expect("diagnostic")["details"],
        json!({"status": 403, "requestId": REQUEST_ID})
    );
    assert_eq!(result["errorMessage"], format!("Unknown: {VALIDATION}"));
    let _ = ok_script();
}

struct InvalidTransport {
    inner: pixy_ai::utils::http::ReqwestFetch,
    attempts: Mutex<Vec<String>>,
}

impl Fetch for InvalidTransport {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.attempts
            .lock()
            .expect("attempts")
            .push(request.headers["amz-sdk-request"].clone());
        let mut request = request.clone();
        request.url = "unsupported://example.test".into();
        Box::pin(async move { self.inner.fetch(&request).await })
    }
}

#[tokio::test(start_paused = true)]
async fn retries_transport_failures_without_changing_the_final_error() {
    let fetch = Arc::new(InvalidTransport {
        inner: pixy_ai::utils::http::ReqwestFetch::new().expect("fetch"),
        attempts: Mutex::new(Vec::new()),
    });
    let (_, result) = run(&strict_model(), hello(), fetch.clone(), |_| {}).await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        "Connection error.: URL scheme is not allowed"
    );
    assert_eq!(
        *fetch.attempts.lock().expect("attempts"),
        ["attempt=1; max=3", "attempt=2; max=3", "attempt=3; max=3"]
    );
}
