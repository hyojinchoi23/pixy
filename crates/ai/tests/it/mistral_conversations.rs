use std::{sync::Arc, sync::Mutex, time::Duration};

use futures::future::BoxFuture;
use pixy_ai::{
    api::mistral_conversations::{self, MistralOptions},
    types::{
        AssistantMessageEvent, CacheRetention, Context, Model, SimpleStreamOptions, StreamError,
        StreamHooks, ThinkingLevel, Tool, TranscriptContext,
    },
    utils::{
        http::{Fetch, HttpResponseInfo},
        transcript::normalize_context,
    },
};
use serde_json::{Value, json};

use crate::provider_support::{
    Capture, Reply, Script, assistant, collect, message, model, user_context, wire,
};

fn mistral_model(id: &str, reasoning: bool, map: Value) -> Model {
    let mut props = json!({
        "id": id, "api": "mistral-conversations", "provider": "mistral",
        "baseUrl": "https://api.mistral.ai", "reasoning": reasoning,
        "input": ["text", "image"], "contextWindow": 128000, "maxTokens": 16384,
    });
    if !map.is_null() {
        props["thinkingLevelMap"] = map;
    }
    model(props)
}

fn large_model() -> Model {
    mistral_model("mistral-large-latest", false, Value::Null)
}

fn sse_body(events: &[Value]) -> String {
    let events: Vec<String> = events
        .iter()
        .map(|event| format!("data: {event}"))
        .collect();
    format!("{}\r\n\r\ndata: [DONE]\r\n\r\n", events.join("\r\n\r\n"))
}

fn terminal_event(reason: &str) -> Value {
    json!({
        "id": "mistral-response-id",
        "model": "mistral-large-latest",
        "choices": [{ "index": 0, "finish_reason": reason, "delta": {} }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 },
    })
}

fn sse_script(events: Vec<Value>) -> Arc<Script> {
    let body = sse_body(&events);
    Script::constant(move || Reply::sse(body.clone()))
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    fetch: Arc<Script>,
    edit: impl FnOnce(&mut MistralOptions),
) -> (Vec<AssistantMessageEvent>, Value) {
    let mut options = MistralOptions::default();
    options.stream.api_key = Some("test".into());
    options.stream.fetch = Some(fetch as Arc<dyn Fetch>);
    edit(&mut options);
    let (events, result) = collect(mistral_conversations::stream(
        Arc::new(model.clone()),
        context,
        options,
    ))
    .await;
    (events, wire(&result))
}

struct Extend {
    extra: Value,
    seen: Mutex<Option<Value>>,
    responses: Mutex<Vec<HttpResponseInfo>>,
}

impl StreamHooks for Extend {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            *self.seen.lock().expect("seen") = Some(payload.clone());
            for (key, value) in self.extra.as_object().expect("extra") {
                payload[key] = value.clone();
            }
            Ok(())
        })
    }

    fn on_response<'a>(
        &'a self,
        response: &'a HttpResponseInfo,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.responses
                .lock()
                .expect("responses")
                .push(response.clone());
            Ok(())
        })
    }
}

#[tokio::test]
async fn serializes_sdk_style_payloads_to_the_mistral_wire_format() {
    let context = normalize_context(Context {
        messages: vec![message(json!({
            "role": "user", "timestamp": 1,
            "content": [
                { "type": "text", "text": "describe" },
                { "type": "image", "data": "aGVsbG8=", "mimeType": "image/png" },
            ],
        }))],
        system_prompt: Some("Be precise".into()),
        tools: vec![Arc::new(Tool {
            name: "lookup".into(),
            description: "Look something up".into(),
            parameters: json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}),
            constrained_sampling: None,
        })],
    });
    let hooks = Arc::new(Extend {
        extra: json!({
            "topP": 0.9,
            "randomSeed": 42,
            "responseFormat": {
                "type": "json_schema",
                "jsonSchema": {
                    "name": "result",
                    "schemaDefinition": { "type": "object", "properties": { "maxTokens": { "type": "number" } } },
                },
            },
            "presencePenalty": 0.1,
            "frequencyPenalty": 0.2,
            "parallelToolCalls": true,
            "safePrompt": true,
        }),
        seen: Mutex::default(),
        responses: Mutex::default(),
    });
    let fetch = Script::constant(|| {
        Reply::sse(sse_body(&[terminal_event("stop")])).header("x-request-id", "request-1")
    });
    let (_, result) = run(&large_model(), context, fetch.clone(), |options| {
        options.stream.api_key = Some("secret".into());
        options.stream.headers =
            serde_json::from_value(json!({"x-custom":"value"})).expect("headers");
        options.stream.max_tokens = Some(123);
        options.prompt_mode = Some("reasoning".into());
        options.reasoning_effort = Some("high".into());
        options.tool_choice = Some(json!({"type":"function","function":{"name":"lookup"}}));
        options.stream.session_id = Some("session-1".into());
        options.stream.hooks = Some(hooks.clone());
    })
    .await;

    assert_eq!(result["stopReason"], "stop");
    let request = &fetch.requests()[0];
    assert_eq!(request.url, "https://api.mistral.ai/v1/chat/completions");
    assert_eq!(request.headers["authorization"], "Bearer secret");
    assert_eq!(request.headers["accept"], "text/event-stream");
    assert_eq!(request.headers["x-affinity"], "session-1");
    assert_eq!(request.headers["x-custom"], "value");
    assert!(
        request.headers["user-agent"]
            .starts_with(pixy_identity::PROVIDER_USER_AGENT_VERSION_PREFIX)
    );
    let seen = hooks.seen.lock().expect("seen").clone().expect("payload");
    assert_eq!(seen["maxTokens"], 123);
    assert_eq!(seen["promptMode"], "reasoning");
    assert_eq!(seen["promptCacheKey"], "session-1");
    let responses = hooks.responses.lock().expect("responses");
    assert_eq!(responses[0].status, 200);
    assert_eq!(
        serde_json::to_value(&responses[0].headers).expect("headers"),
        json!({"content-type":"text/event-stream","x-request-id":"request-1"})
    );

    let wire = &request.body;
    assert_eq!(wire["max_tokens"], 123);
    assert_eq!(wire["prompt_mode"], "reasoning");
    assert_eq!(wire["reasoning_effort"], "high");
    assert_eq!(
        wire["tool_choice"],
        json!({"type":"function","function":{"name":"lookup"}})
    );
    assert_eq!(wire["prompt_cache_key"], "session-1");
    assert_eq!(wire["top_p"], 0.9);
    assert_eq!(wire["random_seed"], 42);
    assert_eq!(wire["presence_penalty"], 0.1);
    assert_eq!(wire["frequency_penalty"], 0.2);
    assert_eq!(wire["parallel_tool_calls"], true);
    assert_eq!(wire["safe_prompt"], true);
    assert_eq!(
        wire["response_format"],
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "result",
                "schema": { "type": "object", "properties": { "maxTokens": { "type": "number" } } },
            },
        })
    );
    for key in ["maxTokens", "promptMode", "promptCacheKey"] {
        assert!(wire.get(key).is_none(), "{key}");
    }
    assert_eq!(
        wire["messages"],
        json!([
            { "role": "system", "content": "Be precise" },
            { "role": "user", "content": [
                { "type": "text", "text": "describe" },
                { "type": "image_url", "image_url": "data:image/png;base64,aGVsbG8=" },
            ] },
        ])
    );
}

#[tokio::test]
async fn serializes_assistant_thinking_tool_calls_and_tool_results_for_replay() {
    let model = large_model();
    let context = crate::provider_support::context(
        vec![
            assistant(
                "mistral-conversations",
                "mistral",
                &model.id,
                json!([
                    { "type": "thinking", "thinking": "reason" },
                    { "type": "text", "text": "answer" },
                    { "type": "toolCall", "id": "abc123456", "name": "lookup", "arguments": { "query": "pi" } },
                ]),
            ),
            message(json!({
                "role": "toolResult", "toolCallId": "abc123456", "toolName": "lookup",
                "content": [
                    { "type": "text", "text": "found" },
                    { "type": "image", "data": "aGVsbG8=", "mimeType": "image/png" },
                ],
                "isError": false, "timestamp": 2,
            })),
        ],
        vec![],
    );
    let fetch = sse_script(vec![terminal_event("stop")]);
    let (_, result) = run(&model, context, fetch.clone(), |_| {}).await;
    assert_eq!(result["stopReason"], "stop");
    assert_eq!(
        fetch.requests()[0].body["messages"],
        json!([
            {
                "role": "assistant",
                "prefix": false,
                "content": [
                    { "type": "thinking", "thinking": [{ "type": "text", "text": "reason" }] },
                    { "type": "text", "text": "answer" },
                ],
                "tool_calls": [{
                    "id": "abc123456",
                    "type": "function",
                    "function": { "name": "lookup", "arguments": "{\"query\":\"pi\"}" },
                    "index": 0,
                }],
            },
            {
                "role": "tool",
                "tool_call_id": "abc123456",
                "name": "lookup",
                "content": [
                    { "type": "text", "text": "found" },
                    { "type": "image_url", "image_url": "data:image/png;base64,aGVsbG8=" },
                ],
            },
        ])
    );
}

#[tokio::test]
async fn parses_native_thinking_text_fragmented_tool_calls_and_cached_token_usage() {
    let model = large_model();
    let events = vec![
        json!({"id":"response-1","model":model.id,"choices":[{"index":0,"finish_reason":null,"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"reason"}]}]}}]}),
        json!({"id":"response-1","model":model.id,"choices":[{"index":0,"finish_reason":null,"delta":{"content":[{"type":"text","text":"answer"}]}}]}),
        json!({"id":"response-1","model":model.id,"choices":[{"index":0,"finish_reason":null,"delta":{"tool_calls":[{"id":"abc123456","index":0,"function":{"name":"lookup","arguments":"{\"query\":"}}]}}]}),
        json!({
            "id": "response-1", "model": model.id,
            "choices": [{"index":0,"finish_reason":"tool_calls","delta":{"tool_calls":[{"index":0,"function":{"name":"","arguments":"\"pi\"}"}}]}}],
            "usage": {"prompt_tokens":10,"completion_tokens":4,"total_tokens":14,"prompt_tokens_details":{"cached_tokens":3}},
        }),
    ];
    let (_, result) = run(&model, user_context("hello"), sse_script(events), |_| {}).await;
    assert_eq!(result["stopReason"], "toolUse");
    assert_eq!(result["rawStopReason"], "tool_calls");
    assert_eq!(result["responseId"], "response-1");
    assert_eq!(
        result["content"],
        json!([
            {"type":"thinking","thinking":"reason"},
            {"type":"text","text":"answer"},
            {"type":"toolCall","id":"abc123456","name":"lookup","arguments":{"query":"pi"}},
        ])
    );
    let usage = &result["usage"];
    assert_eq!(usage["input"], 7);
    assert_eq!(usage["output"], 4);
    assert_eq!(usage["cacheRead"], 3);
    assert_eq!(usage["cacheWrite"], 0);
    assert_eq!(usage["totalTokens"], 14);
}

#[tokio::test]
async fn ignores_empty_content_deltas() {
    let model = mistral_model("zai-glm-5-3", false, Value::Null);
    let thinking = |text: &str| json!({"type":"thinking","thinking":[{"type":"text","text":text}]});
    let tool_call = |arguments: &str, first: bool| {
        let mut call = json!({"index":0,"function":{"name":if first {"read"} else {""},"arguments":arguments}});
        if first {
            call["id"] = json!("abc123456");
        }
        call
    };
    let deltas = vec![
        json!({"content":""}),
        json!({"content":[thinking("first part,")]}),
        json!({"content":""}),
        json!({"content":[{"type":"text","text":""}]}),
        json!({"content":[thinking(" second part."),{"type":"text","text":"Reading."}]}),
        json!({"content":"","tool_calls":[tool_call("", true)]}),
        json!({"content":"","tool_calls":[tool_call("{\"path\":", false)]}),
        json!({"content":"","tool_calls":[tool_call("\"a.txt\"}", false)]}),
        json!({"content":""}),
    ];
    let last = deltas.len() - 1;
    let events = deltas
        .into_iter()
        .enumerate()
        .map(|(index, delta)| {
            json!({"id":"response-1","model":model.id,"choices":[{"index":0,"finish_reason":if index == last {json!("tool_calls")} else {Value::Null},"delta":delta}]})
        })
        .collect();
    let (_, result) = run(&model, user_context("hello"), sse_script(events), |_| {}).await;
    assert_eq!(
        result["content"],
        json!([
            {"type":"thinking","thinking":"first part, second part."},
            {"type":"text","text":"Reading."},
            {"type":"toolCall","id":"abc123456","name":"read","arguments":{"path":"a.txt"}},
        ])
    );
}

#[tokio::test]
async fn forwards_each_parsed_sse_payload_before_normalizing_it() {
    let events = vec![
        json!({"id":"response-1","provider_metadata":{"request":"test"},"choices":[{"index":0,"finish_reason":null,"delta":{"content":"hello"}}]}),
        json!({"id":"response-1","choices":[{"index":0,"finish_reason":"stop","delta":{}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}),
    ];
    let capture = Arc::new(Capture::default());
    let (_, result) = run(
        &large_model(),
        user_context("hello"),
        sse_script(events.clone()),
        |options| {
            options.stream.hooks = Some(capture.clone());
        },
    )
    .await;
    assert_eq!(*capture.events.lock().expect("events"), events);
    assert_eq!(result["stopReason"], "stop");
    assert_eq!(result["content"], json!([{"type":"text","text":"hello"}]));
}

#[tokio::test]
async fn parses_sse_and_utf8_sequences_split_across_transport_chunks() {
    let event = json!({
        "id": "response-bytewise", "model": "mistral-large-latest",
        "choices": [{"index":0,"finish_reason":"stop","delta":{"content":"héllo 🌍"}}],
        "usage": {"prompt_tokens":1,"completion_tokens":2,"total_tokens":3},
    });
    let bytes = format!("data: {event}\r\n\r\ndata: [DONE]\r\n\r\n").into_bytes();
    let chunks: Vec<Vec<u8>> = bytes.iter().map(|byte| vec![*byte]).collect();
    let fetch = Script::constant(move || Reply::chunks(chunks.clone()));
    let (_, result) = run(&large_model(), user_context("hello"), fetch, |_| {}).await;
    assert_eq!(result["stopReason"], "stop");
    assert_eq!(
        result["content"],
        json!([{"type":"text","text":"héllo 🌍"}])
    );
}

#[tokio::test]
async fn honors_case_insensitive_header_overrides_and_explicit_affinity_suppression() {
    let mut model = large_model();
    model.headers = serde_json::from_value(
        json!({"Authorization":"Bearer model-key","X-Affinity":"model-affinity"}),
    )
    .expect("headers");
    let fetch = sse_script(vec![terminal_event("stop")]);
    run(&model, user_context("hello"), fetch.clone(), |options| {
        options.stream.api_key = Some("request-key".into());
        options.stream.session_id = Some("automatic-affinity".into());
        options.stream.headers = serde_json::from_value(
            json!({"authorization":null,"x-affinity":null,"User-Agent":"custom-agent"}),
        )
        .expect("headers");
    })
    .await;
    let headers = &fetch.requests()[0].headers;
    assert!(!headers.contains_key("authorization"));
    assert!(!headers.contains_key("x-affinity"));
    assert_eq!(headers["user-agent"], "custom-agent");
}

#[tokio::test]
async fn aborts_while_waiting_for_an_sse_chunk() {
    let fetch = Script::constant(Reply::pending);
    let signal = tokio_util::sync::CancellationToken::new();
    let mut options = MistralOptions::default();
    options.stream.api_key = Some("test".into());
    options.stream.fetch = Some(fetch as Arc<dyn Fetch>);
    options.stream.signal = Some(signal.clone());
    let stream =
        mistral_conversations::stream(Arc::new(large_model()), user_context("hello"), options);
    let task = tokio::spawn(async move { collect(stream).await.1 });
    tokio::time::sleep(Duration::from_millis(20)).await;
    signal.cancel();
    let result = wire(&task.await.expect("task"));
    assert_eq!(result["stopReason"], "aborted");
}

#[tokio::test]
async fn applies_the_request_timeout_while_waiting_for_response_headers() {
    let fetch = Script::constant(Reply::hang);
    let (_, result) = run(&large_model(), user_context("hello"), fetch, |options| {
        options.stream.timeout_ms = Some(5);
    })
    .await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        "Mistral response headers timed out after 5ms"
    );
}

#[tokio::test]
async fn does_not_abort_an_active_stream_that_lasts_longer_than_the_request_timeout() {
    let thinking = json!({"choices":[{"index":0,"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"x"}]}]}}]});
    let mut chunks: Vec<(Duration, Vec<u8>)> = (0..5)
        .map(|_| {
            (
                Duration::from_millis(10),
                format!("data: {thinking}\n\n").into_bytes(),
            )
        })
        .collect();
    chunks.push((
        Duration::from_millis(10),
        format!("data: {}\n\ndata: [DONE]\n\n", terminal_event("stop")).into_bytes(),
    ));
    let fetch = Script::constant(move || Reply::timed(chunks.clone()));
    let (_, result) = run(&large_model(), user_context("hello"), fetch, |options| {
        options.stream.timeout_ms = Some(20);
    })
    .await;
    assert_eq!(result["stopReason"], "stop");
    assert_eq!(
        result["content"],
        json!([{"type":"thinking","thinking":"xxxxx"}])
    );
}

#[tokio::test]
async fn preserves_http_status_and_response_bodies_in_errors() {
    let fetch = Script::constant(|| Reply::with_status(403, r#"{"message":"blocked by gateway"}"#));
    let (_, result) = run(&large_model(), user_context("hello"), fetch, |_| {}).await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        r#"Mistral API error (403): {"message":"blocked by gateway"}"#
    );
}

#[tokio::test]
async fn falls_back_to_the_status_text_when_the_error_body_is_empty() {
    let fetch = Script::constant(|| Reply::with_status(502, "  "));
    let (_, result) = run(&large_model(), user_context("hello"), fetch, |_| {}).await;
    assert_eq!(
        result["errorMessage"],
        "Mistral API error (502): Bad Gateway"
    );
}

#[tokio::test]
async fn rejects_streaming_events_without_choices() {
    let fetch = Script::constant(|| Reply::sse("data: {\"id\":\"x\"}\n\n"));
    let (_, result) = run(&large_model(), user_context("hello"), fetch, |_| {}).await;
    assert_eq!(result["errorMessage"], "Invalid Mistral streaming event");
}

#[tokio::test]
async fn ends_with_an_error_when_the_stream_has_no_finish_reason() {
    let event = json!({"id":"a","choices":[{"index":0,"delta":{"content":"hi"}}]});
    let (_, result) = run(
        &large_model(),
        user_context("hello"),
        sse_script(vec![event]),
        |_| {},
    )
    .await;
    assert_eq!(
        result["errorMessage"],
        "Mistral stream ended without a finish reason"
    );
}

#[tokio::test]
async fn derives_nine_character_tool_call_ids_from_foreign_ids() {
    let model = large_model();
    let context = crate::provider_support::context(
        vec![
            message(json!({"role":"user","content":"go"})),
            assistant(
                "openai-completions",
                "openai",
                "gpt-x",
                json!([{"type":"toolCall","id":"call|abcdefghijklmnopqrstuvwxyz","name":"lookup","arguments":{}}]),
            ),
            message(
                json!({"role":"toolResult","toolCallId":"call|abcdefghijklmnopqrstuvwxyz","toolName":"lookup","content":[{"type":"text","text":"ok"}],"isError":false}),
            ),
        ],
        vec![],
    );
    let fetch = sse_script(vec![terminal_event("stop")]);
    run(&model, context, fetch.clone(), |_| {}).await;
    let messages = &fetch.requests()[0].body["messages"];
    let id = messages[1]["tool_calls"][0]["id"]
        .as_str()
        .expect("id")
        .to_owned();
    assert_eq!(id.len(), 9);
    assert!(id.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    assert_eq!(messages[2]["tool_call_id"], id.as_str());
}

async fn finish_with(reason: &str) -> Value {
    let fetch = sse_script(vec![terminal_event(reason)]);
    run(&large_model(), user_context("hello"), fetch, |_| {})
        .await
        .1
}

#[tokio::test]
async fn preserves_raw_finish_reasons_for_successful_stops() {
    let message = finish_with("stop").await;
    assert_eq!(message["stopReason"], "stop");
    assert_eq!(message["rawStopReason"], "stop");
    assert!(message.get("errorMessage").is_none());
}

#[tokio::test]
async fn preserves_raw_finish_reasons_for_provider_error_stops() {
    let message = finish_with("error").await;
    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["rawStopReason"], "error");
    assert_eq!(message["errorMessage"], "Provider stopped with: error");
}

#[tokio::test]
async fn treats_unknown_finish_reasons_as_provider_error_stops() {
    let message = finish_with("unmapped_error").await;
    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["rawStopReason"], "unmapped_error");
    assert_eq!(
        message["errorMessage"],
        "Provider stopped with: unmapped_error"
    );
}

fn none_high() -> Value {
    json!({"off":"none","minimal":null,"low":null,"medium":null,"high":"high","xhigh":null,"max":null})
}

fn glm_5_2() -> Value {
    let mut map = none_high();
    map["max"] = json!("max");
    map
}

fn glm_5_3() -> Value {
    let mut map = glm_5_2();
    map["off"] = Value::Null;
    map["low"] = json!("low");
    map
}

async fn capture_payload(model: Model, options: SimpleStreamOptions) -> Value {
    let capture = Capture::failing();
    let mut options = options;
    options.stream.api_key = Some("fake-key".into());
    options.stream.hooks = Some(capture.clone());
    let stream =
        mistral_conversations::stream_simple(Arc::new(model), user_context("Hello"), options)
            .expect("stream");
    collect(stream).await;
    capture.payload()
}

fn reasoning(level: ThinkingLevel) -> SimpleStreamOptions {
    SimpleStreamOptions {
        reasoning: Some(level),
        ..Default::default()
    }
}

#[tokio::test]
async fn uses_prompt_mode_for_reasoning_models_without_a_thinking_level_map() {
    let payload = capture_payload(
        mistral_model("magistral-medium-latest", true, Value::Null),
        reasoning(ThinkingLevel::Medium),
    )
    .await;
    assert_eq!(payload["promptMode"], "reasoning");
    assert!(payload.get("reasoningEffort").is_none());
}

#[tokio::test]
async fn omits_reasoning_controls_for_magistral_when_thinking_is_off() {
    let payload = capture_payload(
        mistral_model("magistral-medium-latest", true, Value::Null),
        SimpleStreamOptions::default(),
    )
    .await;
    assert!(payload.get("promptMode").is_none());
    assert!(payload.get("reasoningEffort").is_none());
}

#[tokio::test]
async fn uses_reasoning_effort_for_models_with_a_thinking_level_map() {
    for id in ["mistral-small-2603", "mistral-medium-latest", "zai-glm-5-2"] {
        let map = if id == "zai-glm-5-2" {
            glm_5_2()
        } else {
            none_high()
        };
        let model = || mistral_model(id, true, map.clone());
        let enabled = capture_payload(model(), reasoning(ThinkingLevel::High)).await;
        assert_eq!(enabled["reasoningEffort"], "high", "{id}");
        assert!(enabled.get("promptMode").is_none());
        let clamped = capture_payload(model(), reasoning(ThinkingLevel::Low)).await;
        assert_eq!(clamped["reasoningEffort"], "high", "{id}");
        let off = capture_payload(model(), SimpleStreamOptions::default()).await;
        assert_eq!(off["reasoningEffort"], "none", "{id}");
        assert!(off.get("promptMode").is_none());
    }
}

#[tokio::test]
async fn sends_max_for_glm_5_2() {
    let payload = capture_payload(
        mistral_model("zai-glm-5-2", true, glm_5_2()),
        reasoning(ThinkingLevel::Max),
    )
    .await;
    assert_eq!(payload["reasoningEffort"], "max");
}

#[tokio::test]
async fn sends_each_supported_level_for_glm_5_3() {
    for (level, expected) in [
        (ThinkingLevel::Low, "low"),
        (ThinkingLevel::High, "high"),
        (ThinkingLevel::Max, "max"),
        (ThinkingLevel::Medium, "high"),
    ] {
        let payload = capture_payload(
            mistral_model("zai-glm-5-3", true, glm_5_3()),
            reasoning(level),
        )
        .await;
        assert_eq!(payload["reasoningEffort"], expected);
        assert!(payload.get("promptMode").is_none());
    }
}

#[tokio::test]
async fn omits_reasoning_controls_for_non_reasoning_models() {
    let payload = capture_payload(
        mistral_model("mistral-medium-2505", false, Value::Null),
        reasoning(ThinkingLevel::Medium),
    )
    .await;
    assert!(payload.get("reasoningEffort").is_none());
    assert!(payload.get("promptMode").is_none());
}

#[tokio::test]
async fn uses_the_session_id_as_prompt_cache_key() {
    let mut options = SimpleStreamOptions::default();
    options.stream.session_id = Some("session-123".into());
    let payload = capture_payload(large_model(), options).await;
    assert_eq!(payload["promptCacheKey"], "session-123");
}

#[tokio::test]
async fn omits_the_prompt_cache_key_when_cache_retention_is_disabled() {
    let mut options = SimpleStreamOptions::default();
    options.stream.session_id = Some("session-123".into());
    options.stream.cache_retention = Some(CacheRetention::None);
    let payload = capture_payload(large_model(), options).await;
    assert!(payload.get("promptCacheKey").is_none());
}

fn tool_context(parameters: Value, strict: &str, name: &str) -> TranscriptContext {
    normalize_context(Context {
        messages: vec![message(json!({"role":"user","content":"Hi"}))],
        system_prompt: None,
        tools: vec![Arc::new(Tool {
            name: name.into(),
            description: "Inspect the schema".into(),
            parameters,
            constrained_sampling: serde_json::from_value(
                json!({"type":"json_schema","strict":strict}),
            )
            .ok(),
        })],
    })
}

#[tokio::test]
async fn serializes_strict_tool_schemas_when_the_model_enables_strict_mode() {
    let mut model = large_model();
    model.compat = serde_json::from_value(json!({"supportsStrictMode":true})).ok();
    model.base_url = "http://127.0.0.1:9".into();
    let capture = Capture::failing();
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("fake-key".into());
    options.stream.hooks = Some(capture.clone());
    let context = tool_context(
        json!({"type":"object","properties":{"nested":{"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}},"required":["nested"]}),
        "require",
        "inspect_schema",
    );
    let stream =
        mistral_conversations::stream_simple(Arc::new(model), context, options).expect("stream");
    let (_, result) = collect(stream).await;
    let payload = capture.payload();
    assert_eq!(payload["tools"].as_array().expect("tools").len(), 1);
    assert_eq!(payload["tools"][0]["function"]["strict"], true);
    let parameters = &payload["tools"][0]["function"]["parameters"];
    assert_eq!(parameters["additionalProperties"], false);
    assert_eq!(
        parameters["properties"]["nested"]["additionalProperties"],
        false
    );
    let message = result
        .read(|message| message.error_message.clone())
        .expect("error");
    assert!(!message.contains("Input validation failed"));
}

#[tokio::test]
async fn does_not_send_strict_tools_unless_the_model_enables_strict_mode() {
    let model = mistral_model("mistral-large-4", false, Value::Null);
    let capture = Capture::failing();
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("fake-key".into());
    options.stream.hooks = Some(capture.clone());
    let context = tool_context(
        json!({"type":"object","properties":{"path":{"type":"string"},"limit":{"type":"number"}},"required":["path"]}),
        "prefer",
        "read",
    );
    let stream =
        mistral_conversations::stream_simple(Arc::new(model), context, options).expect("stream");
    collect(stream).await;
    let payload = capture.payload();
    assert_eq!(payload["tools"][0]["function"]["strict"], false);
    assert_eq!(
        payload["tools"][0]["function"]["parameters"]["required"],
        json!(["path"])
    );
}
