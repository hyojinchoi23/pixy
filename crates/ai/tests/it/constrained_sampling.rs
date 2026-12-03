use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use pixy_ai::{
    api::openai_responses::{self, OpenAIResponsesOptions},
    types::{AssistantMessageEvent, Model, StreamError, Tool, TranscriptContext},
    utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    completions_support::{Outcome, run_responses, run_responses_allowing_rejection},
    provider_support::{Reply, Script, context, data_events, message, model},
};

fn sample_model(compat: Value) -> Model {
    model(json!({
        "id": "gpt-test", "name": "GPT Test", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "reasoning": false, "input": ["text", "image"],
        "contextWindow": 128000, "maxTokens": 4096, "compat": compat,
    }))
}

fn strict_model() -> Model {
    sample_model(json!({"supportsStrictMode": true}))
}

fn grammar_model() -> Model {
    sample_model(json!({"supportsOpenAIGrammarTools": true}))
}

fn payload_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"payload": {"type": "string"}},
        "required": ["payload"],
        "additionalProperties": false,
    })
}

fn tool(overrides: Value) -> Arc<Tool> {
    let mut value = json!({
        "name": "sample_tool", "description": "Sample tool", "parameters": payload_schema(),
    });
    for (key, item) in overrides.as_object().into_iter().flatten() {
        value[key] = item.clone();
    }
    Arc::new(serde_json::from_value(value).expect("tool"))
}

fn grammar_tool() -> Arc<Tool> {
    tool(
        json!({"constrainedSampling": {"type": "grammar", "variants": {"openai_lark": "start: /[a-z]+/"}}}),
    )
}

fn prefer() -> Value {
    json!({"constrainedSampling": {"type": "json_schema", "strict": "prefer"}})
}

fn require() -> Value {
    json!({"constrainedSampling": {"type": "json_schema", "strict": "require"}})
}

fn user_context(tools: Vec<Arc<Tool>>) -> TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": "go", "timestamp": 1}),
        )],
        tools,
    )
}

fn done_script() -> Arc<Script> {
    Script::constant(|| Reply::sse("data: [DONE]\n\n"))
}

async fn convert(model: &Model, tools: Vec<Arc<Tool>>) -> Outcome {
    run_responses_allowing_rejection(
        model,
        user_context(tools),
        json!({"apiKey": "k"}),
        done_script(),
    )
    .await
}

fn first_tool(outcome: &Outcome) -> &Value {
    &outcome.payload["tools"][0]
}

fn error_of(outcome: &Outcome) -> String {
    assert_eq!(
        outcome.message["stopReason"], "error",
        "{}",
        outcome.message
    );
    outcome.message["errorMessage"]
        .as_str()
        .expect("error message")
        .to_owned()
}

fn usage() -> Value {
    json!({"input_tokens": 1, "output_tokens": 1, "total_tokens": 2})
}

fn completed() -> Value {
    json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed", "output": [], "usage": usage()}})
}

fn custom_added(input: &str) -> Value {
    json!({
        "type": "response.output_item.added", "output_index": 0,
        "item": {"type": "custom_tool_call", "call_id": "call_1", "id": "ctc_1", "name": "sample_tool", "input": input},
    })
}

fn custom_delta(delta: &str) -> Value {
    json!({"type": "response.custom_tool_call_input.delta", "output_index": 0, "item_id": "ctc_1", "delta": delta})
}

fn custom_input_done(input: &str) -> Value {
    json!({"type": "response.custom_tool_call_input.done", "output_index": 0, "item_id": "ctc_1", "input": input})
}

fn custom_item_done(input: &str) -> Value {
    json!({
        "type": "response.output_item.done", "output_index": 0,
        "item": {"type": "custom_tool_call", "call_id": "call_1", "id": "ctc_1", "name": "sample_tool", "input": input},
    })
}

async fn stream_events(events: Vec<Value>) -> Outcome {
    let script = Script::constant({
        let body = data_events(events);
        move || Reply::sse(body.clone())
    });
    run_responses(
        &grammar_model(),
        user_context(vec![grammar_tool()]),
        json!({"apiKey": "k"}),
        script,
    )
    .await
}

fn tool_deltas(outcome: &Outcome) -> Vec<String> {
    outcome
        .events
        .iter()
        .filter_map(|event| match event {
            AssistantMessageEvent::ToolCallDelta { delta, .. } => Some(delta.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn converts_supported_constraints_and_falls_back_when_unsupported() {
    let outcome = convert(&strict_model(), vec![tool(prefer())]).await;
    assert_eq!(first_tool(&outcome)["type"], "function");
    assert_eq!(first_tool(&outcome)["name"], "sample_tool");
    assert_eq!(first_tool(&outcome)["strict"], true);

    let unsupported = sample_model(json!({"supportsStrictMode": false}));
    let outcome = convert(&unsupported, vec![tool(require())]).await;
    assert!(
        error_of(&outcome)
            .contains("Tool \"sample_tool\" requires JSON-schema constrained sampling")
    );

    let outcome = convert(&grammar_model(), vec![grammar_tool()]).await;
    let converted = first_tool(&outcome);
    assert_eq!(converted["type"], "custom");
    assert_eq!(converted["name"], "sample_tool");
    assert_eq!(
        converted["format"],
        json!({"type": "grammar", "syntax": "lark", "definition": "start: /[a-z]+/"})
    );

    let empty = tool(json!({"constrainedSampling": {"type": "grammar", "variants": {}}}));
    let outcome = convert(&grammar_model(), vec![empty]).await;
    assert!(error_of(&outcome).contains(
        "Tool \"sample_tool\" cannot use grammar constrained sampling: no supported grammar variant was provided"
    ));

    let neither =
        sample_model(json!({"supportsOpenAIGrammarTools": false, "supportsStrictMode": false}));
    let outcome = convert(&neither, vec![grammar_tool()]).await;
    let fallback = first_tool(&outcome);
    assert_eq!(fallback["type"], "function");
    assert_eq!(fallback["name"], "sample_tool");
    assert!(fallback.get("strict").is_none());

    let disabled = convert(
        &strict_model(),
        vec![tool(json!({"constrainedSampling": false}))],
    )
    .await;
    let plain = convert(&strict_model(), vec![tool(json!({}))]).await;
    assert_eq!(disabled.payload["tools"], plain.payload["tools"]);
}

#[tokio::test]
async fn derives_strict_provider_schemas_without_changing_tool_definitions() {
    let parameters = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "offset": {"type": "number"},
            "metadata": {"type": "object", "properties": {"enabled": {"type": "boolean"}}},
            "nullable": {"anyOf": [{"type": "string"}, {"type": "null"}]},
        },
        "required": ["path", "metadata"],
    });
    let sample = tool(
        json!({"parameters": parameters.clone(), "constrainedSampling": {"type": "json_schema", "strict": "prefer"}}),
    );

    let outcome = convert(&strict_model(), vec![sample.clone()]).await;

    assert_eq!(sample.parameters, parameters);
    assert!(sample.parameters.get("additionalProperties").is_none());
    let strict = &first_tool(&outcome)["parameters"];
    assert_eq!(strict["additionalProperties"], false);
    assert_eq!(
        strict["required"],
        json!(["path", "offset", "metadata", "nullable"])
    );
    assert_eq!(
        strict["properties"]["offset"],
        json!({"anyOf": [{"type": "number"}, {"type": "null"}]})
    );
    assert_eq!(
        strict["properties"]["metadata"]["additionalProperties"],
        false
    );
    assert_eq!(
        strict["properties"]["metadata"]["required"],
        json!(["enabled"])
    );
    assert_eq!(
        strict["properties"]["metadata"]["properties"]["enabled"],
        json!({"anyOf": [{"type": "boolean"}, {"type": "null"}]})
    );
    assert_eq!(
        strict["properties"]["nullable"],
        json!({"anyOf": [{"type": "string"}, {"type": "null"}]})
    );
}

#[tokio::test]
async fn keeps_strict_mode_for_enum_only_schemas() {
    let parameters = json!({
        "type": "object",
        "properties": {"level": {"enum": ["low", "high"]}},
        "required": ["level"],
    });
    assert!(parameters["properties"]["level"].get("type").is_none());
    let sample = tool(
        json!({"parameters": parameters, "constrainedSampling": {"type": "json_schema", "strict": "prefer"}}),
    );

    let outcome = convert(&strict_model(), vec![sample]).await;

    assert_eq!(first_tool(&outcome)["strict"], true);
}

#[tokio::test]
async fn falls_back_or_rejects_schemas_that_cannot_be_safely_converted() {
    let cases = [
        (
            json!({"type": "object", "properties": {"metadata": {"type": "object", "properties": {}, "additionalProperties": {"type": "string"}}}, "required": ["metadata"]}),
            "additionalProperties is unsupported",
        ),
        (
            json!({"allOf": [
                {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]},
                {"type": "object", "properties": {"b": {"type": "number"}}, "required": ["b"]},
            ]}),
            "allOf schemas are unsupported",
        ),
        (
            json!({"type": "object", "properties": {"value": {"anyOf": [
                {"type": "object", "properties": {"nested": {"type": "string"}}, "required": ["nested"]},
                {"type": "null"},
            ]}}, "required": ["value"]}),
            "object and array unions are unsupported",
        ),
        (
            json!({"type": "object", "properties": {"child": {"$ref": "https://example.com/child.json"}}, "required": ["child"]}),
            "$ref schemas are unsupported",
        ),
        (
            json!({"type": "object", "properties": {"commandArguments": {"type": "array", "items": {}}}}),
            "schemas without a type are unsupported",
        ),
        (
            json!({"type": "object", "properties": {"value": {"description": "Any JSON value"}}, "required": ["value"]}),
            "schemas without a type are unsupported",
        ),
        (
            json!({"type": "object", "properties": {"mode": {"const": "fast"}}, "required": ["mode"]}),
            "schemas without a type are unsupported",
        ),
    ];

    for (parameters, error) in cases {
        let preferred = tool(
            json!({"parameters": parameters.clone(), "constrainedSampling": {"type": "json_schema", "strict": "prefer"}}),
        );
        let outcome = convert(&strict_model(), vec![preferred]).await;
        let converted = first_tool(&outcome);
        assert_eq!(converted["strict"], false, "{error}");
        assert_eq!(converted["parameters"], parameters, "{error}");

        let required = tool(
            json!({"parameters": parameters, "constrainedSampling": {"type": "json_schema", "strict": "require"}}),
        );
        let outcome = convert(&strict_model(), vec![required]).await;
        assert!(error_of(&outcome).contains(error), "{error}");
    }
}

fn replay_context(
    api: &str,
    provider: &str,
    model_id: &str,
    arguments: Value,
) -> TranscriptContext {
    context(
        vec![
            message(json!({
                "role": "assistant", "api": api, "provider": provider, "model": model_id,
                "content": [{"type": "toolCall", "id": "call_1|ctc_1", "name": "sample_tool", "arguments": arguments}],
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
                "stopReason": "toolUse", "timestamp": 1,
            })),
            message(json!({
                "role": "toolResult", "toolCallId": "call_1|ctc_1", "toolName": "sample_tool",
                "content": [{"type": "text", "text": "done"}], "isError": false, "timestamp": 2,
            })),
        ],
        vec![grammar_tool()],
    )
}

async fn replay(context: TranscriptContext) -> Outcome {
    run_responses_allowing_rejection(
        &grammar_model(),
        context,
        json!({"apiKey": "k"}),
        done_script(),
    )
    .await
}

#[tokio::test]
async fn replays_grammar_calls_as_custom_responses_items() {
    for invalid in [json!({}), json!({"payload": 42})] {
        let outcome = replay(replay_context(
            "openai-responses",
            "openai",
            "gpt-test",
            invalid,
        ))
        .await;
        assert!(error_of(&outcome).contains(
            "Grammar tool call \"sample_tool\" requires argument \"payload\" to be a string"
        ));
    }

    let outcome = replay(replay_context(
        "openai-responses",
        "openai",
        "gpt-test",
        json!({"payload": "abc"}),
    ))
    .await;

    let input = outcome.payload["input"].as_array().expect("input");
    assert!(input.contains(&json!({
        "type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1", "name": "sample_tool",
        "input": "abc", "status": "completed",
    })));
    assert!(input.contains(&json!({
        "type": "custom_tool_call_output", "call_id": "call_1", "output": "done",
    })));
}

#[tokio::test]
async fn drops_foreign_item_ids_when_replaying_grammar_calls_as_custom_responses_items() {
    let outcome = replay(replay_context(
        "pi-messages",
        "radius",
        "gpt-other",
        json!({"payload": "abc"}),
    ))
    .await;

    let input = outcome.payload["input"].as_array().expect("input");
    let call = input
        .iter()
        .find(|item| item["type"] == "custom_tool_call")
        .expect("custom call");
    assert_eq!(call["call_id"], "call_1");
    assert_eq!(call["input"], "abc");
    assert!(call.get("id").is_none_or(Value::is_null));
}

#[tokio::test]
async fn keeps_grammar_input_json_deltas_append_only() {
    let outcome = stream_events(vec![
        custom_added(""),
        custom_delta("a\""),
        custom_input_done("a\"\nb"),
        custom_item_done("a\"\nb"),
        completed(),
    ])
    .await;
    assert_eq!(
        outcome.message["stopReason"], "toolUse",
        "{}",
        outcome.message
    );
    let joined: String = tool_deltas(&outcome).concat();
    assert_eq!(
        serde_json::from_str::<Value>(&joined).expect("json"),
        json!({"payload": "a\"\nb"})
    );

    let outcome = stream_events(vec![
        custom_added(""),
        custom_delta("a\""),
        custom_input_done("a\"\nb"),
        custom_item_done("changed"),
        completed(),
    ])
    .await;
    assert!(
        error_of(&outcome)
            .contains("grammar tool input for property \"payload\" changed after it was closed")
    );

    let outcome = stream_events(vec![
        custom_added(""),
        custom_delta("a"),
        custom_input_done("a"),
        custom_delta("x"),
        completed(),
    ])
    .await;
    assert!(
        error_of(&outcome)
            .contains("grammar tool input for property \"payload\" changed after it was closed")
    );
}

#[tokio::test]
async fn rejects_a_final_grammar_input_that_does_not_continue_the_streamed_input() {
    let outcome = stream_events(vec![
        custom_added(""),
        custom_delta("abc"),
        custom_input_done("abd"),
        completed(),
    ])
    .await;
    assert!(
        error_of(&outcome)
            .contains("grammar tool input for property \"payload\" changed non-monotonically")
    );
}

#[tokio::test]
async fn streams_custom_tool_input_linearly_in_its_length() {
    async fn run(size: usize) -> (usize, usize, usize) {
        let deltas: Vec<String> = (0..size / 32)
            .map(|index| format!("{:x<32}", format!("chunk {index} \"quoted\" \\ \n")))
            .collect();
        let joined = deltas.concat();
        let mut events = vec![custom_added("")];
        events.extend(deltas.iter().map(|delta| custom_delta(delta)));
        events.push(custom_input_done(&joined));
        events.push(custom_item_done(&joined));
        events.push(completed());
        let outcome = stream_events(events).await;
        assert_eq!(
            outcome.message["stopReason"], "toolUse",
            "{}",
            outcome.message
        );
        let emitted = tool_deltas(&outcome);
        assert_eq!(
            serde_json::from_str::<Value>(&emitted.concat()).expect("json"),
            json!({"payload": joined})
        );
        (
            emitted.iter().map(String::len).sum(),
            emitted.iter().map(String::len).max().unwrap_or(0),
            emitted.len(),
        )
    }

    let (small_total, small_max, small_count) = run(25_600).await;
    let (large_total, large_max, large_count) = run(256_000).await;

    assert!(large_total as f64 / (small_total as f64) < 25.0);
    assert!(large_count as f64 / (small_count as f64) < 25.0);
    assert!(small_max < 512 && large_max < 512);
}

struct GatedFetch {
    chunks: Mutex<Option<mpsc::UnboundedReceiver<Bytes>>>,
}

impl Fetch for GatedFetch {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        let receiver = self
            .chunks
            .lock()
            .expect("receiver")
            .take()
            .expect("one request");
        async move {
            let body = stream::unfold(receiver, |mut receiver| async move {
                receiver.recv().await.map(|chunk| (Ok(chunk), receiver))
            });
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers: HttpHeaders::from([(
                        "content-type".into(),
                        "text/event-stream".into(),
                    )]),
                },
                body: Some(Box::pin(body)),
            })
        }
        .boxed()
    }
}

#[tokio::test]
async fn starts_custom_responses_tool_calls_with_their_initial_input() {
    let (sender, receiver) = mpsc::unbounded_channel();
    let fetch = Arc::new(GatedFetch {
        chunks: Mutex::new(Some(receiver)),
    });
    let mut options: OpenAIResponsesOptions =
        serde_json::from_value(json!({"apiKey": "k"})).expect("options");
    options.stream.fetch = Some(fetch);
    let mut stream = openai_responses::stream(
        Arc::new(grammar_model()),
        user_context(vec![grammar_tool()]),
        options,
    );

    sender
        .send(Bytes::from(data_events(vec![custom_added("a")])))
        .expect("first chunk");
    let mut sender = Some(sender);
    let mut starts = Vec::new();
    let mut deltas = Vec::new();
    while let Some(event) = stream.next().await {
        match event {
            AssistantMessageEvent::ToolCallStart {
                content_index,
                partial,
            } => {
                let arguments = partial.read(|message| {
                    serde_json::to_value(&message.content[content_index]).expect("content")
                        ["arguments"]
                        .clone()
                });
                starts.push(arguments);
                if let Some(sender) = sender.take() {
                    sender
                        .send(Bytes::from(data_events(vec![
                            custom_delta("b"),
                            custom_input_done("abc"),
                            custom_item_done("abc"),
                            completed(),
                        ])))
                        .expect("remaining chunk");
                }
            }
            AssistantMessageEvent::ToolCallDelta { delta, .. } => deltas.push(delta),
            _ => {}
        }
    }
    let result = serde_json::to_value(stream.result().await.expect("result")).expect("message");

    assert_eq!(result["stopReason"], "toolUse", "{result}");
    assert_eq!(starts, vec![json!({"payload": "a"})]);
    assert_eq!(
        result["content"],
        json!([{"type": "toolCall", "id": "call_1|ctc_1", "name": "sample_tool", "arguments": {"payload": "abc"}}])
    );
    assert_eq!(
        serde_json::from_str::<Value>(&deltas.concat()).expect("json"),
        json!({"payload": "abc"})
    );
}
