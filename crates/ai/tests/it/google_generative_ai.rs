use std::sync::Arc;

use pixy_ai::{
    api::google_generative_ai::{self, GoogleOptions},
    types::{AssistantMessageEvent, SimpleStreamOptions, StopReason, ThinkingLevel},
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::provider_support::{
    Adapter, Capture, Reply, Script, chunk_response, collect, data_events, model, user_context,
    wire,
};

fn finish_chunk(reason: &str, include_call: bool) -> Value {
    let mut candidate = json!({ "finishReason": reason });
    if include_call {
        candidate["content"] = json!({
            "parts": [{ "functionCall": { "id": "call-1", "name": "echo", "args": { "value": "truncated" } } }],
        });
    }
    json!({
        "responseId": "google-response-id",
        "candidates": [candidate],
        "usageMetadata": { "promptTokenCount": 1, "candidatesTokenCount": 0, "totalTokenCount": 1 },
    })
}

async fn run_adapter(adapter: Adapter, chunk: Value) -> Value {
    let model = adapter.model("gemini-2.5-flash", json!({}));
    let fetch = chunk_response([chunk]);
    let stream = adapter.stream(&model, user_context("hello"), Some(fetch), None);
    wire(&collect(stream).await.1)
}

#[tokio::test]
async fn preserves_raw_finish_reasons_for_google_generative_ai_errors() {
    let message = run_adapter(
        Adapter::Google,
        finish_chunk("MALFORMED_FUNCTION_CALL", false),
    )
    .await;
    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["rawStopReason"], "MALFORMED_FUNCTION_CALL");
    assert_eq!(
        message["errorMessage"],
        "Provider stopped with: MALFORMED_FUNCTION_CALL"
    );
}

#[tokio::test]
async fn preserves_raw_finish_reasons_for_google_vertex_errors() {
    let message = run_adapter(Adapter::Vertex, finish_chunk("SAFETY", false)).await;
    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["rawStopReason"], "SAFETY");
    assert_eq!(message["errorMessage"], "Provider stopped with: SAFETY");
}

#[tokio::test]
async fn reports_malformed_response_as_a_provider_error_for_each_adapter() {
    for adapter in Adapter::ALL {
        let message = run_adapter(adapter, finish_chunk("MALFORMED_RESPONSE", false)).await;
        assert_eq!(message["stopReason"], "error", "{}", adapter.name());
        assert_eq!(message["rawStopReason"], "MALFORMED_RESPONSE");
        assert_eq!(
            message["errorMessage"],
            "Provider stopped with: MALFORMED_RESPONSE"
        );
    }
}

#[tokio::test]
async fn preserves_max_tokens_with_a_tool_call_as_length() {
    for adapter in Adapter::ALL {
        let message = run_adapter(adapter, finish_chunk("MAX_TOKENS", true)).await;
        assert_eq!(message["stopReason"], "length", "{}", adapter.name());
        assert_eq!(message["rawStopReason"], "MAX_TOKENS");
        assert!(
            message["content"]
                .as_array()
                .expect("content")
                .iter()
                .any(|block| block["type"] == "toolCall")
        );
    }
}

#[tokio::test]
async fn maps_stop_with_a_tool_call_to_tool_use() {
    for adapter in Adapter::ALL {
        let message = run_adapter(adapter, finish_chunk("STOP", true)).await;
        assert_eq!(message["stopReason"], "toolUse", "{}", adapter.name());
        assert_eq!(message["rawStopReason"], "STOP");
        assert!(
            message["content"]
                .as_array()
                .expect("content")
                .iter()
                .any(|block| block["type"] == "toolCall")
        );
    }
}

#[tokio::test]
async fn forwards_each_chunk_in_order_before_normalizing_it() {
    for adapter in Adapter::ALL {
        let chunks = vec![
            json!({"responseId":"resp_google","candidates":[{"content":{"parts":[{"text":"hello"}]}}]}),
            json!({"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":1,"totalTokenCount":3}}),
        ];
        let capture = Arc::new(Capture::default());
        let model = adapter.model("gemini-2.5-flash", json!({}));
        let stream = adapter.stream(
            &model,
            user_context("hello"),
            Some(chunk_response(chunks.clone())),
            Some(capture.clone()),
        );
        let message = wire(&collect(stream).await.1);
        assert_eq!(*capture.events.lock().expect("events"), chunks);
        assert_eq!(message["stopReason"], "stop");
        assert_eq!(message["responseId"], "resp_google");
        assert_eq!(message["content"], json!([{"type":"text","text":"hello"}]));
    }
}

async fn user_agent_of(headers: Option<Value>) -> String {
    let fetch = chunk_response([finish_chunk("STOP", false)]);
    let model = Adapter::Google.model("gemini-2.5-flash", json!({}));
    let mut options = GoogleOptions::default();
    options.stream.api_key = Some("test-api-key".into());
    options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
    if let Some(headers) = headers {
        options.stream.headers = serde_json::from_value(headers).expect("headers");
    }
    let stream = google_generative_ai::stream(Arc::new(model), user_context("hello"), options);
    collect(stream).await;
    fetch.requests()[0].headers["user-agent"].clone()
}

#[tokio::test]
async fn uses_product_user_agent_by_default() {
    assert!(
        user_agent_of(None)
            .await
            .starts_with(pixy_identity::PROVIDER_USER_AGENT_VERSION_PREFIX)
    );
}

#[tokio::test]
async fn lets_explicit_headers_override_the_default_user_agent() {
    assert_eq!(
        user_agent_of(Some(json!({"User-Agent":"custom-agent"}))).await,
        "custom-agent"
    );
}

#[tokio::test]
async fn falls_back_to_the_sdk_user_agent_when_the_identity_one_is_removed() {
    assert!(
        user_agent_of(Some(json!({"user-agent":null})))
            .await
            .starts_with("google-genai-sdk/")
    );
}

#[test]
fn maps_continuation_to_length_in_the_same_way_as_max_tokens() {
    assert_eq!(
        pixy_ai::api::google_shared::map_stop_reason("CONTINUATION").expect("reason"),
        StopReason::Length
    );
}

#[tokio::test]
async fn ends_the_turn_as_length_instead_of_sending_a_continuation_request() {
    let chunk = json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "partial" }] },
            "finishReason": "CONTINUATION",
            "continuationToken": "token-1",
        }],
    });
    let fetch = chunk_response([chunk]);
    let model = |adapter: Adapter| {
        adapter.model(
            "test-model",
            json!({"reasoning":false,"baseUrl":"https://upstream.test/v1","contextWindow":10000,"maxTokens":1000}),
        )
    };
    let mut results = Vec::new();
    for adapter in Adapter::ALL {
        let mut options = SimpleStreamOptions::default();
        options.stream.api_key = Some("test-key".into());
        options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
        let stream = adapter
            .stream_simple(&model(adapter), user_context("hello"), options)
            .expect("stream");
        results.push(wire(&collect(stream).await.1));
    }
    assert_eq!(fetch.requests().len(), 2);
    for result in results {
        assert_eq!(result["stopReason"], "length");
    }
}

#[tokio::test]
async fn distinguishes_a_blocked_prompt_from_an_empty_stream() {
    let safety = json!([{"category":"HARM_CATEGORY_SEXUALLY_EXPLICIT","probability":"HIGH"}]);
    let cases = [
        (
            Adapter::Google,
            json!({"blockReason":"PROHIBITED_CONTENT","safetyRatings":safety}),
            "Google prompt blocked: PROHIBITED_CONTENT. Safety rating: HARM_CATEGORY_SEXUALLY_EXPLICIT (HIGH)",
            "Google stream ended without a finish reason after receiving 0 chunks",
        ),
        (
            Adapter::Vertex,
            json!({"blockReason":"PROHIBITED_CONTENT","blockReasonMessage":"Blocked by policy","safetyRatings":safety}),
            "Google Vertex prompt blocked: PROHIBITED_CONTENT. Blocked by policy. Safety rating: HARM_CATEGORY_SEXUALLY_EXPLICIT (HIGH)",
            "Google Vertex stream ended without a finish reason after receiving 0 chunks",
        ),
    ];
    for (adapter, feedback, blocked_message, empty_message) in cases {
        let model = adapter.model(
            "test-model",
            json!({"reasoning":false,"baseUrl":"https://upstream.test/v1"}),
        );
        for (body, expected) in [
            (
                data_events([json!({"promptFeedback":feedback})]),
                blocked_message,
            ),
            (String::new(), empty_message),
        ] {
            let fetch = Script::constant(move || Reply::sse(body.clone()));
            let stream = adapter
                .stream_simple(
                    &model,
                    user_context("hello"),
                    SimpleStreamOptions {
                        stream: pixy_ai::types::StreamOptions {
                            fetch: Some(fetch as Arc<dyn Fetch>),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
                .expect("stream");
            let message = wire(&collect(stream).await.1);
            assert_eq!(message["stopReason"], "error", "{}", adapter.name());
            assert_eq!(message["errorMessage"], expected);
        }
    }
}

async fn captured_config(
    adapter: Adapter,
    id: &str,
    map: Value,
    reasoning: Option<ThinkingLevel>,
    budgets: Value,
) -> Value {
    let capture = Capture::failing();
    let model = adapter.model(
        id,
        json!({"thinkingLevelMap":map,"baseUrl":"https://example.invalid/v1","maxTokens":4096}),
    );
    let mut options = SimpleStreamOptions {
        reasoning,
        thinking_budgets: serde_json::from_value(budgets).expect("budgets"),
        ..Default::default()
    };
    options.stream.hooks = Some(capture.clone());
    let stream = adapter
        .stream_simple(&model, user_context("Hello"), options)
        .expect("stream");
    let (_, result) = collect(stream).await;
    let error = result.read(|message| message.error_message.clone());
    assert!(error.is_some_and(|error| error.contains("payload captured")));
    capture.payload()["config"]["thinkingConfig"].clone()
}

const LOW_TO_HIGH: fn() -> Value = || json!({"off":null,"minimal":null,"low":"low","medium":"medium","high":"high","xhigh":null,"max":null});

#[tokio::test]
async fn uses_the_lowest_supported_level_when_reasoning_is_omitted() {
    for adapter in Adapter::ALL {
        let config = captured_config(adapter, "gemini-3.8-flash", json!({"off":null,"minimal":null,"low":"low","medium":"medium","high":"high","xhigh":null,"max":null}), None, json!({})).await;
        assert_eq!(config, json!({"thinkingLevel":"LOW"}), "{}", adapter.name());
    }
}

#[tokio::test]
async fn preserves_native_medium_effort_for_gemini_3_1_pro() {
    for adapter in Adapter::ALL {
        let config = captured_config(
            adapter,
            "gemini-3.1-pro-preview",
            LOW_TO_HIGH(),
            Some(ThinkingLevel::Medium),
            json!({}),
        )
        .await;
        assert_eq!(
            config,
            json!({"includeThoughts":true,"thinkingLevel":"MEDIUM"})
        );
    }
}

#[tokio::test]
async fn disables_gemini_2_5_thinking_when_reasoning_is_omitted() {
    for adapter in Adapter::ALL {
        let config = captured_config(adapter, "gemini-2.5-flash", json!({}), None, json!({})).await;
        assert_eq!(config, json!({"thinkingBudget":0}));
    }
}

#[tokio::test]
async fn uses_thinking_levels_for_gemini_4_models() {
    for adapter in Adapter::ALL {
        let config = captured_config(
            adapter,
            "gemini-4-argon",
            json!({}),
            Some(ThinkingLevel::Medium),
            json!({}),
        )
        .await;
        assert_eq!(
            config,
            json!({"includeThoughts":true,"thinkingLevel":"MEDIUM"})
        );
    }
}

#[tokio::test]
async fn sends_xhigh_for_gemini_4_models_that_support_it() {
    for adapter in Adapter::ALL {
        let config = captured_config(
            adapter,
            "gemini-4-hydrogen",
            json!({"off":null,"minimal":null,"low":"low","medium":"medium","high":"high","xhigh":"xhigh","max":null}),
            Some(ThinkingLevel::Xhigh),
            json!({}),
        )
        .await;
        assert_eq!(
            config,
            json!({"includeThoughts":true,"thinkingLevel":"XHIGH"})
        );
    }
}

#[tokio::test]
async fn maps_google_xhigh_and_max_to_a_supported_level() {
    for level in [ThinkingLevel::Xhigh, ThinkingLevel::Max] {
        let config = captured_config(
            Adapter::Google,
            "gemini-3.7-flash",
            json!({"xhigh":"high","max":"high"}),
            Some(level),
            json!({}),
        )
        .await;
        assert_eq!(config["includeThoughts"], true);
        assert_eq!(config["thinkingLevel"], "HIGH");
    }
}

#[tokio::test]
async fn honors_uppercase_provider_values_for_standard_levels() {
    let config = captured_config(
        Adapter::Google,
        "gemini-3.7-flash",
        json!({"high":"LOW"}),
        Some(ThinkingLevel::High),
        json!({}),
    )
    .await;
    assert_eq!(config["thinkingLevel"], "LOW");
}

#[tokio::test]
async fn uses_mapped_levels_for_token_budgets() {
    let config = captured_config(
        Adapter::Google,
        "gemini-2.5-flash",
        json!({"xhigh":"high"}),
        Some(ThinkingLevel::Xhigh),
        json!({"high":1234}),
    )
    .await;
    assert_eq!(config["thinkingBudget"], 1234);
    let config = captured_config(
        Adapter::Vertex,
        "gemini-2.5-flash",
        json!({"max":"high"}),
        Some(ThinkingLevel::Max),
        json!({"high":4321}),
    )
    .await;
    assert_eq!(config["thinkingBudget"], 4321);
}

#[tokio::test]
async fn uses_the_high_token_budget_for_xhigh() {
    let config = captured_config(
        Adapter::Google,
        "gemini-2.5-flash",
        json!({"xhigh":"xhigh"}),
        Some(ThinkingLevel::Xhigh),
        json!({"high":1234}),
    )
    .await;
    assert_eq!(config["thinkingBudget"], 1234);
    let config = captured_config(
        Adapter::Vertex,
        "gemini-2.5-pro",
        json!({"xhigh":"xhigh"}),
        Some(ThinkingLevel::Xhigh),
        json!({}),
    )
    .await;
    assert_eq!(config["thinkingBudget"], 32768);
}

#[tokio::test]
async fn maps_vertex_extended_levels() {
    let config = captured_config(
        Adapter::Vertex,
        "gemini-3.7-flash",
        json!({"xhigh":"high"}),
        Some(ThinkingLevel::Xhigh),
        json!({}),
    )
    .await;
    assert_eq!(config["includeThoughts"], true);
    assert_eq!(config["thinkingLevel"], "HIGH");
}

#[tokio::test]
async fn uses_gemini_2_5_flash_lite_token_budgets() {
    let config = captured_config(
        Adapter::Vertex,
        "gemini-2.5-flash-lite",
        json!({}),
        Some(ThinkingLevel::Minimal),
        json!({}),
    )
    .await;
    assert_eq!(config["thinkingBudget"], 512);
}

#[tokio::test]
async fn builds_the_request_url_headers_and_body_for_the_default_endpoint() {
    let fetch = chunk_response([finish_chunk("STOP", false)]);
    let mut model = Adapter::Google.model("gemini-2.5-flash", json!({"baseUrl":""}));
    model.headers.insert("X-Foo".into(), Some("bar".into()));
    let mut options = GoogleOptions {
        tool_choice: Some("any".into()),
        ..Default::default()
    };
    options.stream.api_key = Some("K".into());
    options.stream.temperature = Some(0.5);
    options.stream.max_tokens = Some(77);
    options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
    let context = pixy_ai::utils::transcript::normalize_context(pixy_ai::types::Context {
        messages: vec![crate::provider_support::message(
            json!({"role":"user","content":"hello"}),
        )],
        system_prompt: Some("SYS".into()),
        tools: vec![Arc::new(pixy_ai::types::Tool {
            name: "t".into(),
            description: "d".into(),
            parameters: json!({"type":"object","properties":{"a":{"const":"x"}}}),
            constrained_sampling: None,
        })],
    });
    collect(google_generative_ai::stream(
        Arc::new(model),
        context,
        options,
    ))
    .await;
    let request = &fetch.requests()[0];
    assert_eq!(
        request.url,
        "https://generativelanguage.googleapis.com/v1/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );
    assert_eq!(request.headers["x-goog-api-key"], "K");
    assert_eq!(request.headers["x-foo"], "bar");
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(
        request.body,
        json!({
            "contents": [{"role":"user","parts":[{"text":"hello"}]}],
            "systemInstruction": {"role":"user","parts":[{"text":"SYS"}]},
            "tools": [{"functionDeclarations":[{"name":"t","description":"d","parametersJsonSchema":{"type":"object","properties":{"a":{"enum":["x"]}}}}]}],
            "toolConfig": {"functionCallingConfig":{"mode":"ANY"}},
            "generationConfig": {"temperature":0.5,"maxOutputTokens":77},
        })
    );
}

#[tokio::test]
async fn appends_the_model_path_to_a_custom_base_url() {
    for (base, id, expected) in [
        (
            "https://h.test/v1beta/",
            "gemini-x",
            "https://h.test/v1beta/models/gemini-x:streamGenerateContent?alt=sse",
        ),
        (
            "https://upstream.test/v1",
            "tunedModels/abc",
            "https://upstream.test/v1/tunedModels/abc:streamGenerateContent?alt=sse",
        ),
        (
            "https://upstream.test/v1",
            "models/gemini-x",
            "https://upstream.test/v1/models/gemini-x:streamGenerateContent?alt=sse",
        ),
    ] {
        let fetch = chunk_response([finish_chunk("STOP", false)]);
        let model = Adapter::Google.model(id, json!({"baseUrl":base}));
        let mut options = GoogleOptions::default();
        options.stream.api_key = Some("K".into());
        options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
        collect(google_generative_ai::stream(
            Arc::new(model),
            user_context("hi"),
            options,
        ))
        .await;
        assert_eq!(fetch.requests()[0].url, expected);
    }
}

#[tokio::test]
async fn rejects_an_invalid_model_name_before_sending() {
    let fetch = chunk_response([finish_chunk("STOP", false)]);
    let model = Adapter::Google.model("bad?model", json!({}));
    let mut options = GoogleOptions::default();
    options.stream.api_key = Some("K".into());
    options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
    let message = wire(
        &collect(google_generative_ai::stream(
            Arc::new(model),
            user_context("hi"),
            options,
        ))
        .await
        .1,
    );
    assert_eq!(message["errorMessage"], "invalid model parameter");
    assert!(fetch.requests().is_empty());
}

#[tokio::test]
async fn requires_an_api_key() {
    let model = Adapter::Google.model("gemini-2.5-flash", json!({}));
    let message = wire(
        &collect(google_generative_ai::stream(
            Arc::new(model),
            user_context("hi"),
            GoogleOptions::default(),
        ))
        .await
        .1,
    );
    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["errorMessage"], "No API key for provider: google");
}

#[tokio::test]
async fn reports_http_errors_with_the_response_body_and_retries_retryable_statuses() {
    let fetch = Script::new(|index, _| {
        if index == 0 {
            Reply::with_status(429, r#"{"error":{"code":429,"message":"slow down"}}"#)
                .header("content-type", "application/json")
                .header("retry-after", "120")
        } else {
            Reply::with_status(400, "plain failure").header("content-type", "text/plain")
        }
    });
    let capture = Arc::new(Capture::default());
    let model = Adapter::Google.model("gemini-2.5-flash", json!({}));
    let mut options = GoogleOptions::default();
    options.stream.api_key = Some("K".into());
    options.stream.max_retries = 1;
    options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
    options.stream.hooks = Some(capture.clone());
    let started = std::time::Instant::now();
    let message = wire(
        &collect(google_generative_ai::stream(
            Arc::new(model),
            user_context("hi"),
            options,
        ))
        .await
        .1,
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(fetch.requests().len(), 2);
    assert_eq!(message["stopReason"], "error");
    assert_eq!(
        message["errorMessage"],
        r#"{"error":{"message":"plain failure","code":400,"status":"Bad Request"}}"#
    );
    let responses = capture.responses.lock().expect("responses");
    assert_eq!(
        responses
            .iter()
            .map(|response| response.status)
            .collect::<Vec<_>>(),
        [429, 400]
    );
    assert!(responses.iter().all(|response| response.headers.is_empty()));
}

#[tokio::test]
async fn reports_error_chunks_inside_the_event_stream() {
    let body = r#"data: {"error":{"code":503,"status":"UNAVAILABLE","message":"busy"}}

"#;
    let fetch = Script::constant(move || Reply::sse(body));
    let model = Adapter::Google.model("gemini-2.5-flash", json!({}));
    let mut options = GoogleOptions::default();
    options.stream.api_key = Some("K".into());
    options.stream.fetch = Some(fetch as Arc<dyn Fetch>);
    let message = wire(
        &collect(google_generative_ai::stream(
            Arc::new(model),
            user_context("hi"),
            options,
        ))
        .await
        .1,
    );
    assert_eq!(
        message["errorMessage"],
        r#"got status: UNAVAILABLE. {"error":{"code":503,"status":"UNAVAILABLE","message":"busy"}}"#
    );
}

#[tokio::test]
async fn streams_thinking_text_and_signatures_in_order() {
    let chunks = [
        json!({"candidates":[{"content":{"parts":[{"text":"plan","thought":true,"thoughtSignature":"sig"}]}}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"more","thought":true}]}}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"answer","thoughtSignature":"text-sig"}]}}]}),
        json!({"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":10,"cachedContentTokenCount":4,"candidatesTokenCount":3,"thoughtsTokenCount":2,"totalTokenCount":15}}),
    ];
    let model = model(
        json!({"id":"gemini-2.5-flash","api":"google-generative-ai","provider":"google","reasoning":true,"cost":{"input":1,"output":2,"cacheRead":0.5,"cacheWrite":0}}),
    );
    let mut options = GoogleOptions::default();
    options.stream.api_key = Some("K".into());
    options.stream.fetch = Some(chunk_response(chunks) as Arc<dyn Fetch>);
    let (events, result) = collect(google_generative_ai::stream(
        Arc::new(model),
        user_context("hi"),
        options,
    ))
    .await;
    let types: Vec<String> = events
        .iter()
        .map(|event| {
            serde_json::to_value(event).expect("event")["type"]
                .as_str()
                .expect("type")
                .to_owned()
        })
        .collect();
    assert_eq!(
        types,
        [
            "start",
            "thinking_start",
            "thinking_delta",
            "thinking_delta",
            "thinking_end",
            "text_start",
            "text_delta",
            "text_end",
            "done"
        ]
    );
    assert!(matches!(
        events.last(),
        Some(AssistantMessageEvent::Done { .. })
    ));
    let message = wire(&result);
    assert_eq!(
        message["content"],
        json!([
            {"type":"thinking","thinking":"planmore","thinkingSignature":"sig"},
            {"type":"text","text":"answer","textSignature":"text-sig"},
        ])
    );
    assert_eq!(message["usage"]["input"], 6);
    assert_eq!(message["usage"]["output"], 5);
    assert_eq!(message["usage"]["cacheRead"], 4);
    assert_eq!(message["usage"]["reasoning"], 2);
    assert_eq!(message["usage"]["totalTokens"], 15);
}

#[tokio::test]
async fn aborts_while_waiting_for_a_chunk() {
    let fetch = Script::constant(Reply::pending);
    let model = Adapter::Google.model("gemini-2.5-flash", json!({}));
    let mut options = GoogleOptions::default();
    options.stream.api_key = Some("K".into());
    options.stream.fetch = Some(fetch as Arc<dyn Fetch>);
    let signal = tokio_util::sync::CancellationToken::new();
    options.stream.signal = Some(signal.clone());
    let stream = google_generative_ai::stream(Arc::new(model), user_context("hi"), options);
    let result = tokio::spawn(async move { collect(stream).await.1 });
    tokio::task::yield_now().await;
    signal.cancel();
    let message = wire(&result.await.expect("task"));
    assert_eq!(message["stopReason"], "aborted");
}
