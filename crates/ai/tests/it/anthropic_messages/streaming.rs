use super::*;
use pixy_ai::types::{StopReason, StreamHooks};

#[derive(Default)]
struct Hooks {
    events: Mutex<Vec<Value>>,
    responses: Mutex<Vec<HttpResponseInfo>>,
    replace: bool,
}

impl StreamHooks for Hooks {
    fn on_provider_stream_event<'a>(
        &'a self,
        event: &'a Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.events.lock().expect("events lock").push(event.clone());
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
                .expect("response lock")
                .push(response.clone());
            Ok(())
        })
    }

    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            if self.replace {
                *payload =
                    json!({"model":"replacement","messages":[],"max_tokens":15,"stream":false});
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn forwards_parsed_events_in_order() {
    let (fetch, mut options) = harness();
    let events = [
        start("msg", "claude-test", json!({"input_tokens":12})),
        block(0, json!({"type":"text"})),
        delta(0, json!({"type":"text_delta","text":"Hello"})),
        stop_block(0),
        message_delta("end_turn", json!({"output_tokens":5})),
        end(),
    ];
    fetch.push(sse(events.clone()));
    let hooks = Arc::new(Hooks::default());
    options.stream.hooks = Some(hooks.clone());
    let (output_events, result) = run(&model(Value::Null), context(), options).await;
    assert_eq!(*hooks.events.lock().expect("events"), events);
    assert_eq!(hooks.responses.lock().expect("responses")[0].status, 200);
    assert!(matches!(
        output_events.as_slice(),
        [
            AssistantMessageEvent::Start { .. },
            AssistantMessageEvent::TextStart { .. },
            AssistantMessageEvent::TextDelta { .. },
            AssistantMessageEvent::TextEnd { .. },
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                ..
            },
        ]
    ));
    assert_eq!(wire(&result)["content"][0]["text"], "Hello");
}

#[tokio::test]
async fn uses_openrouter_reported_total() {
    let (fetch, options) = harness();
    let mut model = model(Value::Null);
    model.provider = "openrouter".into();
    fetch.push(sse([
        start("msg", &model.id, json!({"input_tokens":12})),
        message_delta(
            "end_turn",
            json!({"output_tokens":5,"cost":0.01,"is_byok":false}),
        ),
        end(),
    ]));
    let (_, response) = run(&model, context(), options).await;
    assert_eq!(wire(&response)["usage"]["cost"]["total"], 0.01);
    assert_eq!(wire(&response)["usage"]["cost"]["totalFromProvider"], true);
}

#[tokio::test]
async fn replays_signed_thinking_when_a_proxy_relabels_the_model() {
    let (fetch, options) = harness();
    let model = model(Value::Null);
    fetch.push(sse([
        start("msg", "proxy-model", json!({})),
        block(
            0,
            json!({"type":"thinking","thinking":"reason","signature":"signed"}),
        ),
        stop_block(0),
        message_delta("end_turn", json!({})),
        end(),
    ]));
    let (_, response) = run(&model, context(), options.clone()).await;
    assert_eq!(wire(&response)["responseModel"], "proxy-model");
    assert_eq!(wire(&response)["model"], model.id);
    run(
        &model,
        context_with(vec![user("Hi"), history(&response), user("Next")], vec![]),
        options,
    )
    .await;
    assert_eq!(
        fetch.requests()[1].body["messages"][1]["content"][0],
        json!({"type":"thinking","thinking":"reason","signature":"signed"})
    );
}

#[tokio::test]
async fn charges_for_the_fallback_model() {
    let (fetch, options) = harness();
    let model = model(
        json!({"allowedFallbackModels":[{"provider":"anthropic","model":"fallback","cost":{"input":4,"output":5,"cacheRead":0,"cacheWrite":0}}]}),
    );
    fetch.push(sse([
        start("msg", "fallback", json!({"input_tokens":100})),
        message_delta("end_turn", json!({"output_tokens":20})),
        end(),
    ]));
    let (_, response) = run(&model, context(), options).await;
    let request = &fetch.requests()[0];
    assert!(request.headers["anthropic-beta"].contains("server-side-fallback"));
    assert_eq!(request.body["fallbacks"], json!([{"model":"fallback"}]));
    assert_eq!(wire(&response)["responseModel"], "fallback");
    assert!((response.read(|message| message.usage.cost.total) - 0.0005).abs() < 1e-12);
}

#[tokio::test]
async fn rejects_fallback_after_output_begins() {
    let (fetch, options) = harness();
    fetch.push(sse([
        start("msg", "claude-test", json!({})),
        block(0, json!({"type":"text","text":"started"})),
        block(1, json!({"type":"fallback"})),
    ]));
    let (_, response) = run(&model(Value::Null), context(), options).await;
    assert_eq!(
        wire(&response)["errorMessage"],
        "Anthropic performed an unsupported mid-output model fallback"
    );
    assert_eq!(wire(&response)["content"][0]["text"], "started");
}

#[tokio::test]
async fn forces_streaming_after_payload_replacement() {
    let (fetch, mut options) = harness();
    options.stream.hooks = Some(Arc::new(Hooks {
        replace: true,
        ..Default::default()
    }));
    let (_, response) = run(&model(Value::Null), context(), options).await;
    assert_eq!(wire(&response)["stopReason"], "stop");
    assert_eq!(
        fetch.requests()[0].body,
        json!({"model":"replacement","messages":[],"max_tokens":15,"stream":true})
    );
}

#[tokio::test]
async fn records_transformations_from_final_event() {
    let (fetch, options) = harness();
    let mut start = start("msg", "claude-test", json!({}));
    start["message"]["input_transformations"] = json!([{"type":"draft"}]);
    let mut delta = message_delta("end_turn", json!({}));
    delta["input_transformations"] = json!([{"type":"thinking_block_removed","path":["messages",0],"reason":"prefix_mismatch","extra":"ignored"}]);
    fetch.push(sse([start, delta, end()]));
    let (_, response) = run(&model(Value::Null), context(), options).await;
    let diagnostic = &wire(&response)["diagnostics"][0];
    assert_eq!(diagnostic["type"], "anthropic_input_transformations");
    assert_eq!(
        diagnostic["details"]["transformations"],
        json!([{"type":"thinking_block_removed","path":["messages",0],"reason":"prefix_mismatch"}])
    );
}

#[tokio::test]
async fn repairs_malformed_sse_and_streamed_arguments() {
    let (fetch, options) = harness();
    let mut reply = sse([
        start("msg", "claude-test", json!({})),
        block(
            7,
            json!({"type":"tool_use","id":"toolu_1","name":"read","input":{}}),
        ),
    ]);
    reply.text.push_str("event: content_block_delta\ndata: ");
    reply.text.push_str(r#"{"type":"content_block_delta","index":7,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"A\H\",\"text\":\"col1"#);
    reply.text.push('\t');
    reply.text.push_str(r#"col2\"}"}}"#);
    reply.text.push_str("\n\n");
    reply.text.push_str(
        &sse([
            stop_block(7),
            message_delta("tool_use", json!({"output_tokens":1})),
            end(),
        ])
        .text,
    );
    fetch.push(reply);
    let (events, response) = run(&model(Value::Null), context(), options).await;
    assert_eq!(
        wire(&response)["content"][0]["arguments"],
        json!({"path":r"A\H","text":"col1\tcol2"})
    );
    assert_eq!(wire(&response)["stopReason"], "toolUse");
    assert!(events.iter().any(|event| matches!(
        event,
        AssistantMessageEvent::ToolCallEnd {
            content_index: 0,
            ..
        }
    )));
}

#[tokio::test]
async fn preserves_initial_text_thinking_and_redaction() {
    let (fetch, options) = harness();
    fetch.push(sse([
        start("msg", "claude-test", json!({})),
        block(
            5,
            json!({"type":"thinking","thinking":"initial-","signature":"initial-"}),
        ),
        block(3, json!({"type":"text","text":"first-"})),
        delta(5, json!({"type":"thinking_delta","thinking":"thought"})),
        delta(5, json!({"type":"signature_delta","signature":"signature"})),
        stop_block(5),
        delta(3, json!({"type":"text_delta","text":"text"})),
        stop_block(3),
        block(9, json!({"type":"redacted_thinking","data":"opaque"})),
        stop_block(9),
        message_delta("end_turn", json!({})),
        end(),
    ]));
    let (_, response) = run(&model(Value::Null), context(), options).await;
    assert_eq!(
        wire(&response)["content"],
        json!([
            {"type":"thinking","thinking":"initial-thought","thinkingSignature":"initial-signature"},
            {"type":"text","text":"first-text"},
            {"type":"thinking","thinking":"[Reasoning redacted]","thinkingSignature":"opaque","redacted":true},
        ])
    );
}

#[tokio::test]
async fn preserves_refusal_and_sensitive_stop_details() {
    for (reason, explanation, expected) in [
        ("refusal", Some("Can't do that"), "Can't do that"),
        ("sensitive", None, "Provider stopped with: sensitive"),
    ] {
        let (fetch, options) = harness();
        let mut delta = message_delta(reason, json!({"output_tokens":2}));
        if let Some(explanation) = explanation {
            delta["delta"]["stop_details"] = json!({"explanation":explanation});
        }
        fetch.push(sse([
            start("id", "claude-test", json!({"input_tokens":12})),
            delta,
            end(),
        ]));
        let (_, response) = run(&model(Value::Null), context(), options).await;
        let value = wire(&response);
        assert_eq!(value["stopReason"], "error");
        assert_eq!(value["rawStopReason"], reason);
        assert_eq!(value["errorMessage"], expected);
        assert_eq!(value["usage"]["totalTokens"], 14);
    }
}

#[tokio::test]
async fn preserves_usage_when_delta_has_no_usage_and_ignores_unknown_events() {
    let (fetch, options) = harness();
    let mut reply = sse([
        start(
            "msg",
            "claude-test",
            json!({"input_tokens":10,"output_tokens":3,"cache_read_input_tokens":5,"cache_creation_input_tokens":7}),
        ),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        end(),
    ]);
    reply
        .text
        .push_str("event: metadata\ndata: invalid json\n\n");
    fetch.push(reply);
    let (_, response) = run(&model(Value::Null), context(), options).await;
    assert_eq!(wire(&response)["stopReason"], "stop");
    assert_eq!(wire(&response)["usage"]["totalTokens"], 25);
    assert_eq!(wire(&response)["usage"]["output"], 3);
}

#[tokio::test]
async fn prices_cache_write_breakdowns_from_start_or_delta() {
    for (start_long, delta_long, expected) in [
        (Some(30), None, 0.0001475),
        (None, Some(30), 0.0001475),
        (None, None, 0.000125),
    ] {
        let (fetch, options) = harness();
        let usage = |long: Option<i64>| {
            let mut usage = json!({});
            if let Some(long) = long {
                usage["cache_creation"] = json!({"ephemeral_1h_input_tokens":long});
            }
            usage
        };
        let mut initial = usage(start_long);
        initial["cache_creation_input_tokens"] = json!(100);
        fetch.push(sse([
            start("msg", "claude-test", initial),
            message_delta("end_turn", usage(delta_long)),
            end(),
        ]));
        let (_, response) = run(&model(Value::Null), context(), options).await;
        assert!((response.read(|message| message.usage.cost.cache_write) - expected).abs() < 1e-12);
    }
}

#[tokio::test]
async fn exposes_each_anthropic_http_error_response() {
    let (fetch, mut options) = harness();
    let hooks = Arc::new(Hooks::default());
    options.stream.hooks = Some(hooks.clone());
    options.stream.max_retries = 1;
    for index in 1..=2 {
        let mut rejected = response_error(429, "rate_limit_error", "retry", None);
        rejected.headers.insert("retry-after".into(), "0".into());
        rejected
            .headers
            .insert("x-request-id".into(), format!("req-{index}"));
        fetch.push(rejected);
    }
    let (_, response) = run(&model(Value::Null), context(), options).await;
    let responses = hooks.responses.lock().expect("responses");
    assert_eq!(
        responses
            .iter()
            .map(|response| response.status)
            .collect::<Vec<_>>(),
        [429, 429]
    );
    assert_eq!(responses[0].headers["retry-after"], "0");
    assert_eq!(responses[0].headers["x-request-id"], "req-1");
    assert_eq!(fetch.requests().len(), 2);
    assert_eq!(wire(&response)["stopReason"], "error");
}

#[tokio::test]
async fn keeps_tool_argument_previews_and_final_arguments_separate_from_stream_state() {
    struct YieldingFetch(Vec<String>);

    impl Fetch for YieldingFetch {
        fn fetch<'a>(
            &'a self,
            _: &'a HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
            Box::pin(async move {
                let body = stream::unfold(self.0.clone().into_iter(), |mut chunks| async move {
                    tokio::task::yield_now().await;
                    chunks.next().map(|chunk| (Ok(Bytes::from(chunk)), chunks))
                });
                Ok(HttpResponse {
                    info: HttpResponseInfo {
                        status: 200,
                        headers: HttpHeaders::new(),
                    },
                    body: Some(Box::pin(body)),
                })
            })
        }
    }

    let payload = "a".repeat(5000);
    let text = json!({"path":"/src/file.ts","content":payload}).to_string();
    let pieces: Vec<_> = text
        .as_bytes()
        .chunks(24)
        .map(|bytes| std::str::from_utf8(bytes).expect("ascii"))
        .collect();
    for complete in [true, false] {
        let mut events = vec![
            start("msg", "claude-test", json!({})),
            block(
                3,
                json!({"type":"tool_use","id":"toolu_1","name":"write","input":{}}),
            ),
        ];
        events.extend(
            pieces
                .iter()
                .take(if complete { pieces.len() } else { 20 })
                .map(|piece| delta(3, json!({"type":"input_json_delta","partial_json":piece}))),
        );
        if complete {
            events.extend([stop_block(3), message_delta("tool_use", json!({})), end()]);
        }
        let (_, mut options) = harness();
        options.stream.fetch = Some(Arc::new(YieldingFetch(
            sse(events)
                .text
                .split_inclusive("\n\n")
                .map(str::to_owned)
                .collect(),
        )));
        let mut stream =
            anthropic_messages::stream(Arc::new(model(Value::Null)), context(), options);
        let mut shown = Vec::new();
        while let Some(event) = stream.next().await {
            if let AssistantMessageEvent::ToolCallDelta { partial, .. } = event {
                let partial = wire(&partial);
                let block = &partial["content"][0];
                assert_eq!(block.as_object().expect("tool call").len(), 4);
                if let Some(content) = block["arguments"]["content"].as_str() {
                    assert!(payload.starts_with(content));
                    shown.push(content.len());
                }
            }
        }
        let result = wire(&stream.result().await.expect("result"));
        let block = &result["content"][0];
        assert_eq!(block.as_object().expect("tool call").len(), 4);
        assert_eq!(block["arguments"]["path"], "/src/file.ts");
        if complete {
            assert!(shown.len() > 100);
            assert!(shown.windows(2).all(|adjacent| adjacent[0] <= adjacent[1]));
            assert!(shown.first().expect("first preview") < shown.last().expect("last preview"));
            assert_eq!(block["arguments"]["content"], payload);
            assert_eq!(result["stopReason"], "toolUse");
        } else {
            assert_eq!(
                result["errorMessage"],
                "Anthropic stream ended before message_stop"
            );
            assert_eq!(result["stopReason"], "error");
        }
    }
}
