use pixy_ai::types::TranscriptContext;
use serde_json::{Value, json};

use crate::{
    completions_support::{builtin, completions_model, model_value, ok_script, run_stream},
    provider_support::{context, message, model},
};

fn usage() -> Value {
    json!({
        "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    })
}

fn assistant(content: Value, provider: &str, model: &str, stop: &str, timestamp: i64) -> Value {
    json!({
        "role": "assistant", "content": content, "api": "openai-completions",
        "provider": provider, "model": model, "usage": usage(), "stopReason": stop,
        "timestamp": timestamp,
    })
}

fn transcript(messages: Vec<Value>) -> TranscriptContext {
    context(messages.into_iter().map(message).collect(), vec![])
}

fn gpt_4o_mini(compat: Value) -> pixy_ai::types::Model {
    let mut value = model_value(&builtin("openai", "gpt-4o-mini"));
    value["api"] = json!("openai-completions");
    value["input"] = json!(["text", "image"]);
    match compat {
        Value::Null => {
            value.as_object_mut().expect("model").remove("compat");
        }
        compat => value["compat"] = compat,
    }
    model(value)
}

#[tokio::test]
async fn limits_plain_tool_call_ids_only_when_importing_history_into_openai() {
    let full = "call_0123456789012345678901234567890123456789";
    let limited = "call_01234567890123456789012345678901234";
    let openai = gpt_4o_mini(Value::Null);
    let mut custom = openai.clone();
    custom.provider = "custom".into();
    for (target, source_model, expected) in [
        (&openai, "source-model", limited),
        (&openai, openai.id.as_str(), full),
        (&custom, "source-model", full),
    ] {
        let context = transcript(vec![
            assistant(
                json!([{"type": "toolCall", "id": full, "name": "lookup", "arguments": {}}]),
                "openai",
                source_model,
                "toolUse",
                1,
            ),
            json!({"role": "toolResult", "toolCallId": full, "toolName": "lookup",
                "content": [{"type": "text", "text": "found"}], "isError": false, "timestamp": 2}),
        ]);
        let outcome = run_stream(target, context, json!({}), ok_script()).await;
        let messages = &outcome.request().body["messages"];
        assert_eq!(messages[0]["tool_calls"][0]["id"], expected);
        assert_eq!(messages[1]["tool_call_id"], expected);
    }
}

fn thinking_model() -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "repro-model", "name": "Repro Model", "provider": "repro-provider",
        "baseUrl": "http://127.0.0.1:1", "reasoning": true, "maxTokens": 4096,
        "compat": {"requiresThinkingAsText": true},
    }))
}

fn thinking_context() -> TranscriptContext {
    transcript(vec![
        json!({"role": "user", "content": "hello", "timestamp": 1}),
        assistant(
            json!([
                {"type": "thinking", "thinking": "internal reasoning"},
                {"type": "text", "text": "visible answer"},
            ]),
            "repro-provider",
            "repro-model",
            "stop",
            2,
        ),
        json!({"role": "user", "content": "continue", "timestamp": 3}),
    ])
}

#[tokio::test]
async fn serializes_same_model_thinking_plus_text_replay_as_assistant_text_parts() {
    let outcome = run_stream(
        &thinking_model(),
        thinking_context(),
        json!({}),
        ok_script(),
    )
    .await;
    assert_eq!(
        outcome.payload["messages"][1],
        json!({"role": "assistant", "content": [
            {"type": "text", "text": "internal reasoning"},
            {"type": "text", "text": "visible answer"},
        ]})
    );
}

#[tokio::test]
async fn serializes_same_model_thinking_only_replay_as_assistant_text_parts() {
    let context = transcript(vec![
        json!({"role": "user", "content": "hello", "timestamp": 1}),
        assistant(
            json!([{"type": "thinking", "thinking": "internal reasoning"}]),
            "repro-provider",
            "repro-model",
            "stop",
            2,
        ),
        json!({"role": "user", "content": "continue", "timestamp": 3}),
    ]);
    let outcome = run_stream(&thinking_model(), context, json!({}), ok_script()).await;
    assert_eq!(
        outcome.payload["messages"][1],
        json!({"role": "assistant", "content": [{"type": "text", "text": "internal reasoning"}]})
    );
}

#[tokio::test]
async fn reaches_the_endpoint_when_replay_contains_both_thinking_and_text() {
    let outcome = run_stream(
        &thinking_model(),
        thinking_context(),
        json!({}),
        ok_script(),
    )
    .await;
    assert_eq!(outcome.requests.len(), 1);
    assert_eq!(
        outcome.request().body["messages"][1],
        json!({"role": "assistant", "content": [
            {"type": "text", "text": "internal reasoning"},
            {"type": "text", "text": "visible answer"},
        ]})
    );
    assert_eq!(outcome.message["stopReason"], "stop");
}

fn priority_model(compat: Value) -> pixy_ai::types::Model {
    let mut value = model_value(&builtin("openai", "gpt-4o-mini"));
    value["api"] = json!("openai-completions");
    match compat {
        Value::Null => {
            value.as_object_mut().expect("model").remove("compat");
        }
        compat => value["compat"] = compat,
    }
    model(value)
}

async fn priority_payload(model: pixy_ai::types::Model) -> Value {
    let context = normalized(json!({
        "systemPrompt": "sys",
        "messages": [{"role": "user", "content": "hi", "timestamp": 1}],
    }));
    run_stream(&model, context, json!({"apiKey": "test-key"}), ok_script())
        .await
        .payload
}

fn normalized(value: Value) -> TranscriptContext {
    pixy_ai::utils::transcript::normalize_context(serde_json::from_value(value).expect("context"))
}

#[tokio::test]
async fn sends_compat_vllm_priority_as_the_top_level_priority_request_field() {
    let payload = priority_payload(priority_model(json!({"vllmPriority": 10}))).await;
    assert_eq!(payload["priority"], 10);
}

#[tokio::test]
async fn omits_priority_when_vllm_priority_is_not_set() {
    let payload = priority_payload(priority_model(Value::Null)).await;
    assert!(payload.get("priority").is_none());
}

fn tool_call_context() -> TranscriptContext {
    transcript(vec![
        json!({"role": "user", "content": "Run the command", "timestamp": 1}),
        assistant(
            json!([{"type": "toolCall", "id": "tool-1", "name": "bash", "arguments": {"command": "true"}}]),
            "openai",
            "gpt-4o-mini",
            "toolUse",
            2,
        ),
        json!({
            "role": "toolResult", "toolCallId": "tool-1", "toolName": "bash",
            "content": [{"type": "text", "text": "ok"}], "isError": false, "timestamp": 3,
        }),
        json!({"role": "user", "content": "Thanks", "timestamp": 4}),
    ])
}

fn roles(payload: &Value) -> Vec<String> {
    payload["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| message["role"].as_str().expect("role").to_owned())
        .collect()
}

#[tokio::test]
async fn sends_tool_call_only_assistant_content_for_workers_ai_models() {
    for (id, expected) in [
        ("@cf/ibm-granite/granite-4.0-h-micro", json!("")),
        ("@cf/meta/llama-3.3-70b-instruct-fp8-fast", json!("")),
        ("@cf/openai/gpt-oss-120b", json!("")),
        ("@cf/openai/gpt-oss-20b", json!("")),
        ("@cf/zai-org/glm-5.3", json!(null)),
    ] {
        let model = builtin("cloudflare-workers-ai", id);
        let mut context = serde_json::to_value(&tool_call_context().messages).expect("messages");
        context[1]["provider"] = json!(model.provider);
        context[1]["model"] = json!(model.id);
        let outcome = run_stream(
            &model,
            transcript(context.as_array().expect("messages").clone()),
            json!({"env": {"CLOUDFLARE_ACCOUNT_ID": "test"}}),
            ok_script(),
        )
        .await;
        let messages = outcome.payload["messages"].as_array().expect("messages");
        assert_eq!(
            messages
                .iter()
                .map(|message| message["role"].clone())
                .collect::<Vec<_>>(),
            [
                json!("user"),
                json!("assistant"),
                json!("tool"),
                json!("user")
            ],
            "{id}"
        );
        assert_eq!(messages[1]["content"], expected, "{id}");
        assert_eq!(messages[1]["tool_calls"][0]["id"], "tool-1", "{id}");
    }
}

#[tokio::test]
async fn sends_null_content_for_tool_call_only_assistant_messages_by_default() {
    let outcome = run_stream(
        &gpt_4o_mini(Value::Null),
        tool_call_context(),
        json!({}),
        ok_script(),
    )
    .await;
    let assistants: Vec<&Value> = outcome.payload["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|message| message["role"] == "assistant")
        .collect();
    assert_eq!(assistants.len(), 1);
    assert!(assistants[0]["content"].is_null());
}

#[tokio::test]
async fn sends_empty_string_content_without_inserting_an_assistant_message_after_tool_results() {
    let outcome = run_stream(
        &gpt_4o_mini(json!({"requiresNonNullAssistantContent": true})),
        tool_call_context(),
        json!({}),
        ok_script(),
    )
    .await;
    assert_eq!(
        roles(&outcome.payload),
        ["user", "assistant", "tool", "user"]
    );
    assert_eq!(outcome.payload["messages"][1]["content"], "");
}

#[tokio::test]
async fn still_inserts_an_assistant_message_when_requires_assistant_after_tool_result_is_enabled() {
    let outcome = run_stream(
        &gpt_4o_mini(json!({
            "requiresNonNullAssistantContent": true,
            "requiresAssistantAfterToolResult": true,
        })),
        tool_call_context(),
        json!({}),
        ok_script(),
    )
    .await;
    assert_eq!(
        roles(&outcome.payload),
        ["user", "assistant", "tool", "assistant", "user"]
    );
    let messages = outcome.payload["messages"].as_array().expect("messages");
    assert_eq!(messages[1]["content"], "");
    assert_eq!(messages[3]["content"], "I have processed the tool results.");
}

#[tokio::test]
async fn omits_empty_text_parts_from_user_messages_with_images() {
    let context = transcript(vec![json!({
        "role": "user", "timestamp": 1,
        "content": [
            {"type": "text", "text": ""},
            {"type": "image", "data": "ZmFrZQ==", "mimeType": "image/png"},
        ],
    })]);
    let outcome = run_stream(&gpt_4o_mini(Value::Null), context, json!({}), ok_script()).await;
    assert_eq!(
        outcome.payload["messages"],
        json!([{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,ZmFrZQ=="}},
        ]}])
    );
}

fn read_result(id: &str, timestamp: i64) -> Value {
    json!({
        "role": "toolResult", "toolCallId": id, "toolName": "read",
        "content": [
            {"type": "text", "text": "Read image file [image/png]"},
            {"type": "image", "data": "ZmFrZQ==", "mimeType": "image/png"},
        ],
        "isError": false, "timestamp": timestamp,
    })
}

#[tokio::test]
async fn batches_tool_result_images_after_consecutive_tool_results() {
    let context = transcript(vec![
        json!({"role": "user", "content": "Read the images", "timestamp": 1}),
        assistant(
            json!([
                {"type": "toolCall", "id": "tool-1", "name": "read", "arguments": {"path": "img-1.png"}},
                {"type": "toolCall", "id": "tool-2", "name": "read", "arguments": {"path": "img-2.png"}},
            ]),
            "openai",
            "gpt-4o-mini",
            "toolUse",
            2,
        ),
        read_result("tool-1", 3),
        read_result("tool-2", 4),
    ]);
    let outcome = run_stream(&gpt_4o_mini(Value::Null), context, json!({}), ok_script()).await;
    assert_eq!(
        roles(&outcome.payload),
        ["user", "assistant", "tool", "tool", "user"]
    );
    let messages = outcome.payload["messages"].as_array().expect("messages");
    let parts = messages.last().expect("last")["content"]
        .as_array()
        .expect("parts");
    assert_eq!(
        parts
            .iter()
            .filter(|part| part["type"] == "image_url")
            .count(),
        2
    );
}

#[tokio::test]
async fn uses_no_tool_output_placeholder_for_tool_result_text_without_images() {
    for text in ["", "\r\n", " \n\t"] {
        let context = transcript(vec![
            json!({"role": "user", "content": "Run the command", "timestamp": 1}),
            assistant(
                json!([{"type": "toolCall", "id": "tool-1", "name": "bash", "arguments": {"command": "true"}}]),
                "openai",
                "gpt-4o-mini",
                "toolUse",
                2,
            ),
            json!({
                "role": "toolResult", "toolCallId": "tool-1", "toolName": "bash",
                "content": [{"type": "text", "text": text}], "isError": false, "timestamp": 3,
            }),
        ]);
        let outcome = run_stream(&gpt_4o_mini(Value::Null), context, json!({}), ok_script()).await;
        let tool = outcome.payload["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| message["role"] == "tool")
            .expect("tool message");
        assert_eq!(tool["content"], "(no tool output)", "{text:?}");
        assert!(
            !tool["content"]
                .as_str()
                .expect("content")
                .contains("see attached image")
        );
    }
}

#[tokio::test]
async fn keeps_the_value_of_integer_priorities_outside_the_integer_range() {
    for value in [
        -9_223_372_036_854_775_808.0,
        18_446_744_073_709_551_616.0,
        1e21,
    ] {
        let payload = priority_payload(priority_model(json!({"vllmPriority": value}))).await;
        assert_eq!(payload["priority"].as_f64(), Some(value));
    }
}

#[tokio::test]
async fn serializes_integer_priorities_beyond_2_pow_53_as_javascript_does() {
    for (value, text) in [
        (0.0, "0"),
        (-0.0, "0"),
        (-5.0, "-5"),
        (9_007_199_254_740_991.0, "9007199254740991"),
        (9_007_199_254_740_992.0, "9007199254740992"),
        (-9_007_199_254_740_992.0, "-9007199254740992"),
        (9_007_199_254_740_994.0, "9007199254740994"),
        (1_152_921_504_606_846_976.0, "1152921504606847000"),
        (9_223_372_036_854_774_784.0, "9223372036854775000"),
        (18_446_744_073_709_549_568.0, "18446744073709550000"),
        (10_000_000_000_000_002_048.0, "10000000000000002000"),
    ] {
        let payload = priority_payload(priority_model(json!({"vllmPriority": value}))).await;
        assert_eq!(payload["priority"].to_string(), text, "{value}");
        assert!(
            payload
                .to_string()
                .contains(&format!("\"priority\":{text}")),
            "{value}"
        );
    }
}
