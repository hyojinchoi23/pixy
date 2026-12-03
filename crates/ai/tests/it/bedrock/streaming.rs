use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use pixy_ai::types::{AssistantMessageEvent, Model};
use serde_json::{Value, json};

use super::{event, exception, hello, ok_script, payload::gpt_model, reply, run};
use crate::provider_support::{Capture, Script};

fn stream_model() -> Model {
    crate::provider_support::model(json!({
        "id": "global.anthropic.claude-test",
        "name": "Claude Test",
        "api": "bedrock-converse-stream",
        "provider": "amazon-bedrock",
        "baseUrl": "https://bedrock-runtime.us-east-1.amazonaws.com",
        "reasoning": false,
        "input": ["text"],
        "contextWindow": 200000,
        "maxTokens": 64000,
    }))
}

fn redacted_events(bytes: &[u8]) -> Vec<Vec<u8>> {
    vec![
        event("messageStart", json!({"role": "assistant"})),
        event(
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"redactedContent": STANDARD.encode(bytes)}}}),
        ),
        event("contentBlockStop", json!({"contentBlockIndex": 0})),
        event(
            "contentBlockDelta",
            json!({"contentBlockIndex": 1, "delta": {"text": "done"}}),
        ),
        event("contentBlockStop", json!({"contentBlockIndex": 1})),
        event("messageStop", json!({"stopReason": "end_turn"})),
    ]
}

const BYTES: [u8; 10] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];

#[tokio::test]
async fn forwards_sdk_stream_items_in_order_before_normalizing_them() {
    let frames = vec![
        event("messageStart", json!({"role": "assistant"})),
        event(
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"text": "hello"}}),
        ),
        event(
            "messageStop",
            json!({"stopReason": "end_turn", "additionalModelResponseFields": {"source": "test"}}),
        ),
        event(
            "metadata",
            json!({"usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}}),
        ),
    ];
    let capture = Arc::new(Capture::default());
    let script = Script::constant(move || reply(frames.clone()));
    let hooks = capture.clone();
    let (_, result) = run(
        &super::builtin("us.anthropic.claude-opus-4-8"),
        hello(),
        script,
        move |options| {
            options.stream.hooks = Some(hooks);
        },
    )
    .await;
    assert_eq!(
        *capture.events.lock().expect("events"),
        vec![
            json!({"messageStart": {"role": "assistant"}}),
            json!({"contentBlockDelta": {"contentBlockIndex": 0, "delta": {"text": "hello"}}}),
            json!({"messageStop": {"stopReason": "end_turn", "additionalModelResponseFields": {"source": "test"}}}),
            json!({"metadata": {"usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}}}),
        ]
    );
    assert_eq!(result["stopReason"], "stop");
    assert_eq!(
        result["content"],
        json!([{"type": "text", "text": "hello"}])
    );
}

#[tokio::test]
async fn forwards_sdk_error_items_before_reporting_them() {
    let script = Script::constant(|| {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            exception(
                "internalServerException",
                json!({"message": "bedrock stream failed"}),
            ),
        ])
    });
    let capture = Arc::new(Capture::default());
    let hooks = capture.clone();
    let (_, result) = run(
        &super::builtin("us.anthropic.claude-opus-4-8"),
        hello(),
        script,
        move |options| {
            options.stream.hooks = Some(hooks);
        },
    )
    .await;
    assert_eq!(
        *capture.events.lock().expect("events"),
        vec![
            json!({"messageStart": {"role": "assistant"}}),
            json!({"internalServerException": {"message": "bedrock stream failed"}}),
        ]
    );
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        "Internal server error: bedrock stream failed"
    );
}

async fn stop_reason(reason: &str) -> Value {
    let reason = reason.to_owned();
    let script = Script::constant(move || {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            event("messageStop", json!({"stopReason": reason})),
        ])
    });
    run(
        &super::builtin("us.anthropic.claude-opus-4-8"),
        hello(),
        script,
        |_| {},
    )
    .await
    .1
}

#[tokio::test]
async fn preserves_raw_bedrock_stop_reasons_for_successful_stops() {
    let message = stop_reason("end_turn").await;
    assert_eq!(message["stopReason"], "stop");
    assert_eq!(message["rawStopReason"], "end_turn");
    assert!(message.get("errorMessage").is_none());
}

#[tokio::test]
async fn preserves_raw_bedrock_stop_reasons_for_provider_error_stops() {
    let message = stop_reason("guardrail_intervened").await;
    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["rawStopReason"], "guardrail_intervened");
    assert_eq!(
        message["errorMessage"],
        "Provider stopped with: guardrail_intervened"
    );
}

#[tokio::test]
async fn prices_the_1h_cache_details_at_2x_while_preserving_the_total_cache_write() {
    let script = Script::constant(|| {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            event(
                "metadata",
                json!({"usage": {
                    "inputTokens": 100, "outputTokens": 5, "totalTokens": 1_000_105,
                    "cacheWriteInputTokens": 1_000_000,
                    "cacheDetails": [
                        {"ttl": "1h", "inputTokens": 150_000},
                        {"ttl": "5m", "inputTokens": 600_000},
                        {"ttl": "1h", "inputTokens": 250_000},
                    ],
                }}),
            ),
            event("messageStop", json!({"stopReason": "end_turn"})),
        ])
    });
    let model = super::builtin("us.anthropic.claude-opus-4-8");
    let (_, result) = run(&model, hello(), script, |_| {}).await;
    assert_eq!(result["usage"]["cacheWrite"], 1_000_000);
    assert_eq!(result["usage"]["cacheWrite1h"], 400_000);
    let expected = (600_000.0 * model.cost.rates.cache_write
        + 400_000.0 * model.cost.rates.input * 2.0)
        / 1_000_000.0;
    let actual = result["usage"]["cost"]["cacheWrite"]
        .as_f64()
        .expect("cost");
    assert!((actual - expected).abs() < 1e-10, "{actual} vs {expected}");
}

#[tokio::test]
async fn does_not_fail_the_stream_when_reasoning_arrives_as_redacted_content() {
    let script = Script::constant(|| reply(redacted_events(&BYTES)));
    let (_, result) = run(&gpt_model(), hello(), script, |_| {}).await;
    assert_ne!(result["stopReason"], "error", "{result}");
    assert_eq!(result["content"][0]["type"], "thinking");
    assert_eq!(
        result["content"][1],
        json!({"type": "text", "text": "done"})
    );
    assert_eq!(result["content"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn preserves_the_encrypted_reasoning_payload_on_the_assistant_message() {
    let script = Script::constant(|| reply(redacted_events(&BYTES)));
    let (_, result) = run(&gpt_model(), hello(), script, |_| {}).await;
    let thinking = &result["content"][0];
    assert_eq!(thinking["redacted"], true);
    assert_eq!(thinking["thinkingSignature"], STANDARD.encode(BYTES));
    assert!(thinking.get("redactedChunks").is_none());
}

#[tokio::test]
async fn encodes_the_payload_when_the_stream_never_sends_content_block_stop() {
    let script = Script::constant(|| {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            event(
                "contentBlockDelta",
                json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"redactedContent": STANDARD.encode(BYTES)}}}),
            ),
            event("messageStop", json!({"stopReason": "end_turn"})),
        ])
    });
    let (_, result) = run(&gpt_model(), hello(), script, |_| {}).await;
    let thinking = &result["content"][0];
    assert_eq!(thinking["thinkingSignature"], STANDARD.encode(BYTES));
    assert!(thinking.get("redactedChunks").is_none());
    assert!(thinking.get("index").is_none());
}

#[tokio::test]
async fn joins_encrypted_reasoning_split_across_deltas() {
    let (head, tail) = BYTES.split_at(7);
    let (head, tail) = (STANDARD.encode(head), STANDARD.encode(tail));
    let script = Script::constant(move || {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            event(
                "contentBlockDelta",
                json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"redactedContent": head}}}),
            ),
            event(
                "contentBlockDelta",
                json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"redactedContent": tail}}}),
            ),
            event("contentBlockStop", json!({"contentBlockIndex": 0})),
            event("messageStop", json!({"stopReason": "end_turn"})),
        ])
    });
    let (_, result) = run(&gpt_model(), hello(), script, |_| {}).await;
    assert_eq!(
        result["content"][0]["thinkingSignature"],
        STANDARD.encode(BYTES)
    );
    assert_eq!(result["content"][0]["thinking"], "[Reasoning redacted]");
}

fn write_call(size: usize) -> (Value, String) {
    let content: String = (0..20_000)
        .map(|line| format!("const line{line} = \"value {line}\"; // \\ done\n"))
        .collect();
    let args = json!({"path": "/src/file.ts", "content": &content[..size]});
    let text = args.to_string();
    (args, text)
}

fn state_events(text: &str) -> Vec<Vec<u8>> {
    let mut frames = vec![
        event("messageStart", json!({"role": "assistant"})),
        event(
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"redactedContent": STANDARD.encode([1_u8, 2])}}}),
        ),
        event(
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"redactedContent": STANDARD.encode([3_u8])}}}),
        ),
        event("contentBlockStop", json!({"contentBlockIndex": 0})),
        event(
            "contentBlockStart",
            json!({"contentBlockIndex": 1, "start": {"toolUse": {"toolUseId": "tool_1", "name": "write"}}}),
        ),
    ];
    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(32) {
        let piece: String = chunk.iter().collect();
        frames.push(event(
            "contentBlockDelta",
            json!({"contentBlockIndex": 1, "delta": {"toolUse": {"input": piece}}}),
        ));
    }
    frames.push(event("contentBlockStop", json!({"contentBlockIndex": 1})));
    frames.push(event("messageStop", json!({"stopReason": "tool_use"})));
    frames
}

#[tokio::test]
async fn keeps_stream_state_off_partial_blocks_and_finishes_the_tool_call_with_its_exact_arguments()
{
    let (args, text) = write_call(5_000);
    let script = Script::constant(move || reply(state_events(&text)));
    let (events, result) = run(&stream_model(), hello(), script, |_| {}).await;
    let allowed = |kind: &str| match kind {
        "text" => vec!["type", "text", "textSignature"],
        "thinking" => vec!["type", "thinking", "thinkingSignature", "redacted"],
        _ => vec!["type", "id", "name", "arguments", "argumentsError"],
    };
    let expected = args["content"].as_str().expect("content");
    let mut shown = 0;
    for event in &events {
        let partial = match event {
            AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. } => continue,
            AssistantMessageEvent::Start { partial }
            | AssistantMessageEvent::ToolCallDelta { partial, .. } => partial,
            _ => continue,
        };
        let value = serde_json::to_value(partial).expect("partial");
        for block in value["content"].as_array().into_iter().flatten() {
            let kind = block["type"].as_str().expect("type");
            for key in block.as_object().expect("block").keys() {
                assert!(allowed(kind).contains(&key.as_str()), "{kind}.{key}");
            }
        }
        if matches!(event, AssistantMessageEvent::ToolCallDelta { .. })
            && let Some(partial) = value["content"][1]["arguments"]["content"].as_str()
        {
            assert!(expected.starts_with(partial));
            assert!(partial.len() >= shown);
            shown = partial.len();
        }
    }
    assert_eq!(result["stopReason"], "toolUse", "{result}");
    assert_eq!(
        result["content"],
        json!([
            {"type": "thinking", "thinking": "[Reasoning redacted]", "thinkingSignature": "AQID", "redacted": true},
            {"type": "toolCall", "id": "tool_1", "name": "write", "arguments": args},
        ])
    );
}

#[tokio::test]
async fn grows_cpu_time_linearly_in_the_argument_text() {
    let run_size = |size: usize| async move {
        let (_, text) = write_call(size);
        let script = Script::constant(move || reply(state_events(&text)));
        let started = cpu_time::ThreadTime::now();
        let (_, result) = run(&stream_model(), hello(), script, |_| {}).await;
        assert_eq!(result["stopReason"], "toolUse", "{result}");
        started.elapsed().as_secs_f64()
    };
    let small = run_size(40_000).await.max(0.001);
    let large = run_size(400_000).await;
    assert!(
        large / small < 25.0,
        "ten times the text took {:.1}x",
        large / small
    );
}

#[tokio::test]
async fn reports_the_provider_response_headers_before_stream_consumption() {
    let script = Script::constant(|| {
        crate::provider_support::Reply::chunks(vec![])
            .header("content-type", "application/vnd.amazon.eventstream")
            .header("x-amzn-requestid", "req-123")
            .header("x-bifrost-provider", "bedrock")
            .header("x-bifrost-resolved-model", "us.anthropic.claude-opus-4-8")
    });
    let capture = Arc::new(Capture::default());
    let hooks = capture.clone();
    let (_, result) = run(
        &super::builtin("us.anthropic.claude-opus-4-8"),
        hello(),
        script,
        move |options| {
            options.stream.hooks = Some(hooks);
            options
                .stream
                .env
                .insert("AWS_BEDROCK_FORCE_HTTP1".into(), "1".into());
            options
                .stream
                .env
                .insert("AWS_BEDROCK_SKIP_AUTH".into(), "1".into());
        },
    )
    .await;
    assert_eq!(result["stopReason"], "error");
    let responses = capture.responses.lock().expect("responses");
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0].status, 200);
    assert_eq!(responses[0].headers["x-amzn-requestid"], "req-123");
    assert_eq!(responses[0].headers["x-bifrost-provider"], "bedrock");
    assert_eq!(
        responses[0].headers["x-bifrost-resolved-model"],
        "us.anthropic.claude-opus-4-8"
    );
}

#[tokio::test]
async fn rejects_a_corrupt_event_stream_frame() {
    let mut frame = event("messageStart", json!({"role": "assistant"}));
    let last = frame.len() - 1;
    frame[last] ^= 0xff;
    let script = Script::constant(move || reply(vec![frame.clone()]));
    let (_, result) = run(&stream_model(), hello(), script, |_| {}).await;
    assert_eq!(result["stopReason"], "error");
    assert!(
        result["errorMessage"]
            .as_str()
            .is_some_and(|message| message.contains("checksum"))
    );
    let _ = ok_script();
}

#[tokio::test]
async fn settles_message_start_before_later_frames_in_the_same_chunk() {
    use futures::StreamExt;
    use pixy_ai::api::bedrock_converse_stream;

    let chunk: Vec<u8> = [
        event("messageStart", json!({"role": "assistant"})),
        event(
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"text": "hello"}}),
        ),
        event("contentBlockStop", json!({"contentBlockIndex": 0})),
        event("messageStop", json!({"stopReason": "end_turn"})),
    ]
    .concat();
    let script = Script::constant(move || reply(vec![chunk.clone()]));
    let mut options = super::options(|_| {});
    options.stream.fetch = Some(script);
    let mut stream = bedrock_converse_stream::stream(
        Arc::new(super::builtin("us.anthropic.claude-opus-4-8")),
        hello(),
        options,
    );
    let mut blocks_at_start = None;
    while let Some(event) = stream.next().await {
        if let AssistantMessageEvent::Start { partial } = &event {
            blocks_at_start = Some(super::wire(partial)["content"].as_array().map(Vec::len));
        }
    }
    assert_eq!(blocks_at_start, Some(Some(0)));
}
