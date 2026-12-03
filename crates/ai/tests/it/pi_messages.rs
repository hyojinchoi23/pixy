use std::{sync::Arc, time::Duration};

use base64::Engine;
use futures::StreamExt;
use pixy_ai::{
    api::{
        mistral_conversations::{self, MistralOptions},
        openai_codex_responses::{self, OpenAICodexResponsesOptions},
        pi_messages::{self, PiMessagesOptions},
    },
    providers::radius::radius_provider,
    types::{AssistantMessageEvent, Context, Model, SimpleStreamOptions, StreamHooks},
    utils::{http::Fetch, transcript::normalize_context},
};
use serde_json::{Value, json};

use crate::{
    provider_support::{Capture, Reply, Script, collect, data_events, message, model, wire},
    support::one_shot::plain_numbers,
};

fn gateway_model() -> Model {
    model(json!({
        "id": "auto", "name": "Radius Auto", "api": "pi-messages", "provider": "radius",
        "baseUrl": "http://gateway.test/v1", "maxTokens": 16384,
        "cost": { "input": 1, "output": 2, "cacheRead": 0.1, "cacheWrite": 0.2 },
    }))
}

fn hello() -> Context {
    Context {
        messages: vec![message(
            json!({"role": "user", "content": "Hello", "timestamp": 1}),
        )],
        system_prompt: None,
        tools: vec![],
    }
}

fn usage() -> Value {
    json!({
        "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 15,
        "cost": { "input": 0.1, "output": 0.2, "cacheRead": 0, "cacheWrite": 0, "total": 0.3 },
    })
}

fn sse_script(events: Vec<Value>) -> Arc<Script> {
    let body = data_events(events);
    Script::constant(move || Reply::sse(body.clone()))
}

fn options(script: &Arc<Script>) -> PiMessagesOptions {
    let mut options = PiMessagesOptions::default();
    options.stream.api_key = Some("test-key".into());
    options.stream.fetch = Some(script.clone() as Arc<dyn Fetch>);
    options
}

async fn run(
    script: &Arc<Script>,
    edit: impl FnOnce(&mut PiMessagesOptions),
) -> (Vec<AssistantMessageEvent>, Value) {
    let mut options = options(script);
    edit(&mut options);
    let (events, result) = collect(pi_messages::stream(
        Arc::new(gateway_model()),
        normalize_context(hello()),
        options,
    ))
    .await;
    (events, wire(&result))
}

#[tokio::test]
async fn streams_text_and_tool_calls_and_resolves_the_terminal_message() {
    let script = sse_script(vec![
        json!({"type": "start"}),
        json!({"type": "text_start", "contentIndex": 0}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "Hel"}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "lo"}),
        json!({"type": "text_end", "contentIndex": 0, "content": "Hello"}),
        json!({"type": "toolcall_start", "contentIndex": 1, "id": "call_1", "toolName": "read"}),
        json!({"type": "toolcall_delta", "contentIndex": 1, "delta": "{\"path\":"}),
        json!({"type": "toolcall_delta", "contentIndex": 1, "delta": "\"a.txt\"}"}),
        json!({"type": "toolcall_end", "contentIndex": 1,
            "toolCall": {"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "a.txt"}}}),
        json!({"type": "done", "reason": "toolUse", "usage": usage(), "responseId": "resp_1",
            "responseModel": "claude-opus-5-5", "providerThinkingLevel": "high"}),
    ]);
    let (events, message) = run(&script, |options| {
        options.stream.session_id = Some("session-1".into());
        options.tool_choice = Some(json!("auto"));
        options.stream.max_tokens = Some(100);
        options
            .stream
            .headers
            .insert("x-custom".into(), Some("1".into()));
    })
    .await;

    assert!(matches!(events[0], AssistantMessageEvent::Start { .. }));
    assert_eq!(message["stopReason"], "toolUse");
    assert_eq!(plain_numbers(message["usage"].clone()), usage());
    assert_eq!(message["responseId"], "resp_1");
    assert_eq!(message["providerThinkingLevel"], "high");
    assert_eq!(message["model"], "auto");
    assert_eq!(message["responseModel"], "claude-opus-5-5");
    assert_eq!(message["provider"], "radius");
    assert_eq!(
        message["content"],
        json!([
            {"type": "text", "text": "Hello"},
            {"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "a.txt"}},
        ])
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AssistantMessageEvent::TextDelta { .. }))
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AssistantMessageEvent::ToolCallEnd { .. }))
            .count(),
        1
    );

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.url, "http://gateway.test/v1/messages");
    assert_eq!(request.headers["authorization"], "Bearer test-key");
    assert_eq!(request.headers["x-custom"], "1");
    assert_eq!(
        request.body,
        json!({
            "model": "auto",
            "context": {"messages": [{"role": "user", "content": "Hello", "timestamp": 1}]},
            "options": {"maxTokens": 100, "sessionId": "session-1", "toolChoice": "auto"},
        })
    );
}

#[tokio::test]
async fn forwards_parsed_wire_events_in_order_before_converting_them() {
    let wire_events = vec![
        json!({"type": "start"}),
        json!({"type": "text_start", "contentIndex": 0}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "Hello", "gatewayField": "upstream-value"}),
        json!({"type": "text_end", "contentIndex": 0, "content": "Hello"}),
        json!({"type": "done", "reason": "stop", "usage": usage(), "responseId": "resp_1"}),
    ];
    let script = sse_script(wire_events.clone());
    let capture = Arc::new(Capture::default());
    let mut simple = SimpleStreamOptions::default();
    simple.stream.api_key = Some("test-key".into());
    simple.stream.fetch = Some(script.clone() as Arc<dyn Fetch>);
    simple.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let stream = pi_messages::stream_simple(
        Arc::new(gateway_model()),
        normalize_context(hello()),
        simple,
    )
    .expect("stream");
    let (_, result) = collect(stream).await;
    let message = wire(&result);

    assert_eq!(*capture.events.lock().expect("events"), wire_events);
    assert_eq!(message["stopReason"], "stop");
    assert_eq!(message["responseId"], "resp_1");
    assert!(message.get("responseModel").is_none());
    assert_eq!(
        message["content"],
        json!([{"type": "text", "text": "Hello"}])
    );
}

#[tokio::test]
async fn skips_wire_events_whose_data_is_null() {
    let script = sse_script(vec![
        json!({"type": "start"}),
        Value::Null,
        json!({"type": "done", "reason": "stop", "usage": usage(), "responseId": "resp_1"}),
    ]);
    let capture = Arc::new(Capture::default());
    let (_, message) = run(&script, |options| {
        options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    })
    .await;

    assert_eq!(
        *capture.events.lock().expect("events"),
        vec![
            json!({"type": "start"}),
            json!({"type": "done", "reason": "stop", "usage": usage(), "responseId": "resp_1"}),
        ]
    );
    assert_eq!(message["stopReason"], "stop");
}

#[tokio::test]
async fn appends_debug_and_reports_response_headers_to_the_response_hook() {
    let body = data_events([json!({"type": "done", "reason": "stop", "usage": usage()})]);
    let script = Script::constant(move || {
        Reply::sse(body.clone()).header("x-pi-gateway-upstream-provider", "anthropic")
    });
    let capture = Arc::new(Capture::default());
    let (_, message) = run(&script, |options| {
        options.debug = true;
        options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    })
    .await;

    assert_eq!(message["stopReason"], "stop");
    assert_eq!(
        script.requests()[0].url,
        "http://gateway.test/v1/messages?debug=1"
    );
    let responses = capture.responses.lock().expect("responses");
    assert_eq!(
        responses[0].headers["x-pi-gateway-upstream-provider"],
        "anthropic"
    );
}

#[tokio::test]
async fn surfaces_backend_error_responses_with_diagnostics() {
    let script = Script::constant(|| {
        Reply::with_status(
            401,
            json!({"error": {"message": "Token expired", "code": "unauthorized"}}).to_string(),
        )
    });
    let (_, message) = run(&script, |options| {
        options.stream.api_key = Some("stale".into());
    })
    .await;

    assert_eq!(message["stopReason"], "error");
    let text = message["errorMessage"].as_str().expect("message");
    assert!(text.contains("401"), "{text}");
    assert!(text.contains("Token expired"), "{text}");
    assert!(text.contains("unauthorized"), "{text}");
    assert_eq!(
        message["diagnostics"][0]["type"],
        "pi_messages_response_failure"
    );
    assert_eq!(message["diagnostics"][0]["details"]["status"], 401);
    assert_eq!(message["diagnostics"][0]["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn propagates_server_sent_error_events() {
    let script = sse_script(vec![
        json!({"type": "start"}),
        json!({"type": "error", "reason": "error", "usage": usage(),
            "errorMessage": "Upstream failed", "responseModel": "claude-opus-5-5"}),
    ]);
    let (_, message) = run(&script, |_| {}).await;

    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["errorMessage"], "Upstream failed");
    assert_eq!(plain_numbers(message["usage"].clone()), usage());
    assert_eq!(message["responseModel"], "claude-opus-5-5");
}

#[tokio::test]
async fn errors_when_no_api_key_is_provided() {
    let script = sse_script(vec![]);
    let (_, message) = run(&script, |options| options.stream.api_key = None).await;

    assert_eq!(message["stopReason"], "error");
    assert!(
        message["errorMessage"]
            .as_str()
            .expect("message")
            .contains("No API key provided")
    );
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn rejects_content_indexes_that_are_not_the_next_or_an_existing_block() {
    let cases: Vec<Vec<Value>> = vec![
        vec![json!({"type": "text_start", "contentIndex": 4294967000_u64})],
        vec![json!({"type": "text_start", "contentIndex": "__proto__"})],
        vec![
            json!({"type": "text_start", "contentIndex": 0}),
            json!({"type": "toolcall_end", "contentIndex": "__proto__", "toolCall": {"polluted": true}}),
        ],
        vec![json!({"type": "text_delta", "contentIndex": 0, "delta": "x"})],
    ];
    for case in cases {
        let mut events = vec![json!({"type": "start"})];
        events.extend(case);
        events.push(json!({"type": "done", "reason": "stop", "usage": usage()}));
        let (_, message) = run(&sse_script(events), |_| {}).await;

        assert_eq!(message["stopReason"], "error");
        assert!(
            message["errorMessage"]
                .as_str()
                .expect("message")
                .contains("Invalid contentIndex")
        );
        assert!(message["content"].as_array().expect("content").len() <= 1);
    }
}

#[tokio::test]
async fn errors_when_the_stream_ends_without_a_terminal_event() {
    let script = sse_script(vec![
        json!({"type": "start"}),
        json!({"type": "text_start", "contentIndex": 0}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "partial"}),
    ]);
    let (_, message) = run(&script, |_| {}).await;

    assert_eq!(message["stopReason"], "error");
    assert!(
        message["errorMessage"]
            .as_str()
            .expect("message")
            .contains("stream ended without a terminal event")
    );
}

#[tokio::test]
async fn the_radius_provider_streams_through_pi_messages() {
    let script = sse_script(vec![
        json!({"type": "done", "reason": "stop", "usage": usage(), "responseId": "resp_1"}),
    ]);
    let provider = radius_provider(Default::default());
    let mut simple = SimpleStreamOptions::default();
    simple.stream.api_key = Some("test-key".into());
    simple.stream.fetch = Some(script.clone() as Arc<dyn Fetch>);
    let stream = provider
        .stream_simple(
            Arc::new(gateway_model()),
            normalize_context(hello()),
            simple,
        )
        .expect("stream");
    let (_, result) = collect(stream).await;

    assert_eq!(wire(&result)["stopReason"], "stop");
    assert_eq!(script.requests().len(), 1);
}

fn write_call(size: usize) -> (Value, String) {
    let content: String = (0..20_000)
        .map(|line| format!("const line{line} = \"value {line}\"; // \\ done\n"))
        .collect();
    let content: String = content.chars().take(size).collect();
    let args = json!({"path": "/src/file.ts", "content": content});
    let text = args.to_string();
    (args, text)
}

fn split_chars(text: &str, size: usize) -> Vec<String> {
    text.chars()
        .collect::<Vec<_>>()
        .chunks(size)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

#[tokio::test]
async fn shows_growing_partial_arguments_and_finishes_with_the_exact_arguments() {
    let (args, text) = write_call(5_000);
    let mut chunks: Vec<(Duration, Vec<u8>)> = Vec::new();
    let mut push = |event: Value| {
        chunks.push((
            Duration::from_millis(1),
            format!("data: {event}\n\n").into_bytes(),
        ));
    };
    push(json!({"type": "start"}));
    push(json!({"type": "toolcall_start", "contentIndex": 0, "id": "call_1", "toolName": "write"}));
    for delta in split_chars(&text, 24) {
        push(json!({"type": "toolcall_delta", "contentIndex": 0, "delta": delta}));
    }
    push(json!({"type": "toolcall_end", "contentIndex": 0,
        "toolCall": {"type": "toolCall", "id": "call_1", "name": "write", "arguments": args}}));
    push(json!({"type": "done", "reason": "toolUse", "usage": usage()}));
    let chunks = std::sync::Mutex::new(Some(chunks));
    let script = Script::constant(move || {
        Reply::timed(chunks.lock().expect("chunks").take().expect("one request"))
    });

    let mut stream = pi_messages::stream(
        Arc::new(gateway_model()),
        normalize_context(hello()),
        options(&script),
    );
    let full = args["content"].as_str().expect("content").to_owned();
    let mut shown = 0;
    let mut partials = 0;
    while let Some(event) = stream.next().await {
        let partial = match &event {
            AssistantMessageEvent::Done { message, .. } => message.clone(),
            AssistantMessageEvent::Error { error, .. } => error.clone(),
            AssistantMessageEvent::ToolCallDelta { partial, .. }
            | AssistantMessageEvent::ToolCallStart { partial, .. }
            | AssistantMessageEvent::ToolCallEnd { partial, .. }
            | AssistantMessageEvent::Start { partial } => partial.clone(),
            _ => continue,
        };
        let snapshot = wire(&partial);
        for block in snapshot["content"].as_array().expect("content") {
            let keys: Vec<&String> = block.as_object().expect("block").keys().collect();
            for key in keys {
                assert!(
                    [
                        "type",
                        "id",
                        "name",
                        "arguments",
                        "argumentsError",
                        "thoughtSignature",
                        "namespace"
                    ]
                    .contains(&key.as_str()),
                    "stream state leaked into {key}"
                );
            }
        }
        if let AssistantMessageEvent::ToolCallDelta { content_index, .. } = &event
            && let Some(shown_content) =
                snapshot["content"][*content_index]["arguments"]["content"].as_str()
        {
            partials += 1;
            assert!(full.starts_with(shown_content));
            assert!(shown_content.len() >= shown);
            shown = shown_content.len();
        }
    }
    let message = wire(&stream.result().await.expect("result"));
    assert_eq!(message["stopReason"], "toolUse");
    assert!(partials > 100, "{partials}");
    assert_eq!(
        message["content"],
        json!([{"type": "toolCall", "id": "call_1", "name": "write", "arguments": args}])
    );
}

#[tokio::test]
async fn uses_the_injected_fetch_for_mistral_codex_sse_and_pi_messages_http_requests() {
    let script = Script::constant(|| {
        Reply::with_status(
            401,
            json!({"error": {"message": "upstream rejected request"}}).to_string(),
        )
    });
    let fetch = script.clone() as Arc<dyn Fetch>;
    let upstream = |api: &str| {
        Arc::new(model(json!({
            "id": "test-model", "api": api, "provider": "test-provider",
            "baseUrl": "https://upstream.test/v1", "contextWindow": 10_000, "maxTokens": 1_000,
        })))
    };
    let context = || normalize_context(hello());

    let mut mistral = MistralOptions::default();
    mistral.stream.api_key = Some("test-key".into());
    mistral.stream.fetch = Some(fetch.clone());
    mistral_conversations::stream(upstream("mistral-conversations"), context(), mistral)
        .result()
        .await
        .expect("mistral result");

    let account = base64::engine::general_purpose::STANDARD.encode(
        json!({"https://api.openai.com/auth": {"chatgpt_account_id": "account"}}).to_string(),
    );
    let mut codex = OpenAICodexResponsesOptions::default();
    codex.stream.api_key = Some(format!("header.{account}.signature"));
    codex.stream.fetch = Some(fetch.clone());
    codex.stream.transport = Some("sse".into());
    codex.stream.max_retries = 0;
    openai_codex_responses::stream(upstream("openai-codex-responses"), context(), codex)
        .result()
        .await
        .expect("codex result");

    let mut gateway = PiMessagesOptions::default();
    gateway.stream.api_key = Some("test-key".into());
    gateway.stream.fetch = Some(fetch);
    pi_messages::stream(upstream("pi-messages"), context(), gateway)
        .result()
        .await
        .expect("pi-messages result");

    assert_eq!(script.requests().len(), 3);
}
