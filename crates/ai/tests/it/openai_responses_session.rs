use std::sync::Arc;

use pixy_ai::types::TranscriptContext;
use serde_json::{Value, json};

use crate::{
    completions_support::{Outcome, builtin, model_value, run_responses},
    provider_support::{Reply, Script, context, message, model},
};

fn sse_events(events: Vec<Value>) -> Arc<Script> {
    Script::constant(move || {
        Reply::sse(
            events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect::<String>(),
        )
    })
}

fn thinking_level_map() -> Value {
    json!({
        "off": "none", "minimal": null, "low": "low", "medium": "medium",
        "high": "high", "xhigh": "xhigh", "max": "max",
    })
}

fn open_ai_model(compat: Value) -> pixy_ai::types::Model {
    model(json!({
        "id": "gpt-6-luna", "name": "GPT-6 Luna", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "reasoning": true, "thinkingLevelMap": thinking_level_map(),
        "contextWindow": 272000, "maxTokens": 128000, "compat": compat,
    }))
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text, "timestamp": 0})
}

fn tool_result(call_id: &str) -> Value {
    json!({
        "role": "toolResult", "toolCallId": call_id, "toolName": "lookup",
        "content": [{"type": "text", "text": "result"}], "isError": false, "timestamp": 0,
    })
}

fn update(effort: &str) -> Value {
    json!({"type": "configuration_update", "reasoning": {"effort": effort}})
}

fn response_events(with_tool_call: bool) -> Vec<Value> {
    let item = if with_tool_call {
        json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup", "arguments": "{}", "status": "completed"})
    } else {
        json!({"type": "message", "id": "msg_resp_1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "answer", "annotations": []}]})
    };
    vec![
        json!({"type": "response.created", "response": {"id": "resp_1"}}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": item}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed"}}),
    ]
}

fn transcript(messages: &[Value]) -> TranscriptContext {
    context(messages.iter().cloned().map(message).collect(), vec![])
}

async fn run_open_ai(
    messages: &[Value],
    effort: Option<&str>,
    api_key: &str,
    model: &pixy_ai::types::Model,
    with_tool_call: bool,
) -> Outcome {
    let mut options = json!({"apiKey": api_key});
    if let Some(effort) = effort {
        options["reasoningEffort"] = json!(effort);
    }
    let outcome = run_responses(
        model,
        transcript(messages),
        options,
        sse_events(response_events(with_tool_call)),
    )
    .await;
    assert_ne!(
        outcome.message["stopReason"], "error",
        "{}",
        outcome.message
    );
    outcome
}

fn input_of(outcome: &Outcome) -> Vec<Value> {
    outcome.payload["input"].as_array().cloned().expect("input")
}

#[tokio::test]
async fn keeps_reasoning_effort_constant_and_only_appends_input_when_the_level_changes() {
    let model = open_ai_model(json!({"supportsMidConvoEffort": true}));
    let mut history = vec![user("one")];
    let first = run_open_ai(&history, Some("high"), "sk-test", &model, false).await;
    history.push(first.message.clone());
    history.push(user("two"));
    let second = run_open_ai(&history, Some("high"), "sk-test", &model, false).await;
    history.push(second.message.clone());
    history.push(user("three"));
    let third = run_open_ai(&history, Some("low"), "sk-test", &model, false).await;

    assert_eq!(
        input_of(&first),
        vec![
            json!({"role": "user", "content": [{"type": "input_text", "text": "one"}]}),
            update("high")
        ]
    );
    for outcome in [&first, &second, &third] {
        assert_eq!(outcome.payload["reasoning"]["effort"], "medium");
    }
    assert_eq!(
        input_of(&second)[..input_of(&first).len()],
        input_of(&first)[..]
    );
    assert_eq!(
        input_of(&third)[..input_of(&second).len()],
        input_of(&second)[..]
    );
    let updates: Vec<Value> = input_of(&third)
        .into_iter()
        .filter(|item| item["type"] == "configuration_update")
        .collect();
    assert_eq!(updates, vec![update("high"), update("high"), update("low")]);
    assert_eq!(input_of(&third).last(), Some(&update("low")));
    let levels: Vec<&Value> = [&first, &second, &third]
        .iter()
        .map(|outcome| &outcome.message["providerThinkingLevel"])
        .collect();
    assert_eq!(levels, [&json!("high"), &json!("high"), &json!("low")]);
}

#[tokio::test]
async fn applies_a_level_change_made_during_a_tool_loop_to_the_next_reply() {
    let model = open_ai_model(json!({"supportsMidConvoEffort": true}));
    let mut history = vec![user("one")];
    let tool_call = run_open_ai(&history, Some("high"), "sk-test", &model, true).await;
    history.push(tool_call.message.clone());
    history.push(tool_result("call_1|fc_1"));
    let after_tool = run_open_ai(&history, Some("low"), "sk-test", &model, false).await;
    let before = input_of(&tool_call);
    assert_eq!(input_of(&after_tool)[..before.len()], before[..]);
    let input = input_of(&after_tool);
    let tail = &input[input.len() - 2..];
    assert_eq!(tail[0]["type"], "function_call_output");
    assert_eq!(tail[0]["call_id"], "call_1");
    assert_eq!(tail[1], update("low"));
    assert_eq!(after_tool.message["providerThinkingLevel"], "low");
}

#[tokio::test]
async fn adds_items_only_before_replies_recorded_by_this_model() {
    let unstamped = run_open_ai(
        &[user("one")],
        Some("high"),
        "sk-test",
        &open_ai_model(json!({})),
        false,
    )
    .await
    .message;
    let mut other_provider = unstamped.clone();
    other_provider["provider"] = json!("opencode");
    other_provider["providerThinkingLevel"] = json!("high");
    let mut other_model = unstamped.clone();
    other_model["model"] = json!("gpt-6-sol");
    other_model["providerThinkingLevel"] = json!("high");
    let mut recorded = unstamped.clone();
    recorded["providerThinkingLevel"] = json!("high");
    let outcome = run_open_ai(
        &[
            user("one"),
            unstamped,
            user("two"),
            other_provider,
            user("three"),
            other_model,
            user("four"),
            recorded,
            user("five"),
        ],
        Some("low"),
        "sk-test",
        &open_ai_model(json!({"supportsMidConvoEffort": true})),
        false,
    )
    .await;
    let kinds: Vec<String> = input_of(&outcome)
        .iter()
        .map(|item| {
            item.get("type")
                .or_else(|| item.get("role"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "user",
            "message",
            "user",
            "message",
            "user",
            "message",
            "user",
            "configuration_update",
            "message",
            "user",
            "configuration_update",
        ]
    );
    let updates: Vec<Value> = input_of(&outcome)
        .into_iter()
        .filter(|item| item["type"] == "configuration_update")
        .collect();
    assert_eq!(updates, vec![update("high"), update("low")]);
}

#[tokio::test]
async fn sends_the_level_as_reasoning_effort_in_other_cases() {
    let cases = [
        (
            "chatgpt-access-token",
            open_ai_model(json!({"supportsMidConvoEffort": true})),
            Some("low"),
            "low",
        ),
        (
            "sk-test",
            open_ai_model(json!({"supportsMidConvoEffort": false})),
            Some("low"),
            "low",
        ),
        (
            "sk-test",
            open_ai_model(json!({"supportsMidConvoEffort": true})),
            None,
            "none",
        ),
    ];
    for (api_key, model, level, effort) in cases {
        let first = run_open_ai(&[user("one")], Some("high"), api_key, &model, false).await;
        let outcome = run_open_ai(
            &[user("one"), first.message.clone(), user("two")],
            level,
            api_key,
            &model,
            false,
        )
        .await;
        assert_eq!(outcome.payload["reasoning"]["effort"], effort, "{api_key}");
        assert!(
            !input_of(&outcome)
                .iter()
                .any(|item| item["type"] == "configuration_update"),
            "{api_key}"
        );
        assert!(
            outcome
                .message
                .get("providerThinkingLevel")
                .is_none_or(Value::is_null),
            "{api_key}"
        );
    }
}

fn gpt_5_4() -> pixy_ai::types::Model {
    model(json!({
        "id": "gpt-5.4", "name": "GPT-5.4", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "reasoning": true, "contextWindow": 400000, "maxTokens": 128000,
    }))
}

fn hi() -> TranscriptContext {
    transcript(&[user("hi")])
}

fn function_call_events() -> Vec<Value> {
    vec![
        json!({"type": "response.output_item.added", "sequence_number": 0, "output_index": 0, "item": {
            "type": "function_call", "id": "fc_test", "call_id": "call_test", "name": "lookup", "arguments": ""}}),
        json!({"type": "response.output_item.done", "sequence_number": 1, "output_index": 0, "item": {
            "type": "function_call", "id": "fc_test", "call_id": "call_test", "name": "lookup",
            "arguments": "{\"value\":\"hello\"}", "namespace": "dynamic_tools"}}),
        json!({"type": "response.completed", "sequence_number": 2, "response": {"id": "resp_test", "status": "completed"}}),
    ]
}

fn replay_input(outcome: &Outcome, kind: &str) -> Option<Value> {
    input_of(outcome)
        .into_iter()
        .find(|item| item["type"] == kind)
}

#[tokio::test]
async fn omits_an_absent_error_message() {
    let outcome = run_responses(
        &gpt_5_4(),
        hi(),
        json!({"apiKey": "test"}),
        sse_events(function_call_events()),
    )
    .await;
    assert!(
        outcome
            .message
            .get("errorMessage")
            .is_none_or(Value::is_null)
    );
}

#[tokio::test]
async fn round_trips_a_function_namespace_received_only_on_output_item_done() {
    let first = run_responses(
        &gpt_5_4(),
        hi(),
        json!({"apiKey": "test"}),
        sse_events(function_call_events()),
    )
    .await;
    let call = &first.message["content"][0];
    assert_eq!(call["id"], "call_test|fc_test");
    assert_eq!(call["name"], "lookup");
    assert_eq!(call["arguments"], json!({"value": "hello"}));
    assert_eq!(call["namespace"], "dynamic_tools");
    let second = run_responses(
        &gpt_5_4(),
        transcript(&[
            json!({"role": "user", "content": "x", "timestamp": 0}),
            first.message.clone(),
        ]),
        json!({"apiKey": "test"}),
        Script::constant(|| Reply::sse("data: [DONE]\n\n")),
    )
    .await;
    let replayed = replay_input(&second, "function_call").expect("function_call");
    assert_eq!(replayed["id"], "fc_test");
    assert_eq!(replayed["call_id"], "call_test");
    assert_eq!(replayed["name"], "lookup");
    assert_eq!(replayed["arguments"], "{\"value\":\"hello\"}");
    assert_eq!(replayed["namespace"], "dynamic_tools");
}

#[tokio::test]
async fn round_trips_a_custom_tool_namespace_received_only_on_output_item_done() {
    let tool: pixy_ai::types::Tool = serde_json::from_value(json!({
        "name": "query", "description": "Query",
        "parameters": {"type": "object", "properties": {"input": {"type": "string"}}, "required": ["input"]},
        "constrainedSampling": {"type": "grammar", "variants": {"openai_lark": "start: /[a-z]+/"}},
    }))
    .expect("tool");
    let mut value = model_value(&builtin("openai", "gpt-5.4"));
    value["compat"]["supportsOpenAIGrammarTools"] = json!(true);
    let model = model(value);
    let events = vec![
        json!({"type": "response.output_item.added", "sequence_number": 0, "output_index": 0, "item": {
            "type": "custom_tool_call", "id": "ctc_test", "call_id": "call_test", "name": "query", "input": ""}}),
        json!({"type": "response.output_item.done", "sequence_number": 1, "output_index": 0, "item": {
            "type": "custom_tool_call", "id": "ctc_test", "call_id": "call_test", "name": "query",
            "input": "hello", "namespace": "dynamic_tools"}}),
        json!({"type": "response.completed", "sequence_number": 2, "response": {"id": "resp_test", "status": "completed"}}),
    ];
    let with_tool = |messages: Vec<Value>| {
        context(
            messages.into_iter().map(message).collect(),
            vec![Arc::new(tool.clone())],
        )
    };
    let first = run_responses(
        &model,
        with_tool(vec![user("hi")]),
        json!({"apiKey": "test"}),
        sse_events(events),
    )
    .await;
    let call = &first.message["content"][0];
    assert_eq!(call["id"], "call_test|ctc_test");
    assert_eq!(call["name"], "query");
    assert_eq!(call["arguments"], json!({"input": "hello"}));
    assert_eq!(call["namespace"], "dynamic_tools");
    let second = run_responses(
        &model,
        with_tool(vec![user("x"), first.message.clone()]),
        json!({"apiKey": "test"}),
        Script::constant(|| Reply::sse("data: [DONE]\n\n")),
    )
    .await;
    let replayed = replay_input(&second, "custom_tool_call").expect("custom_tool_call");
    assert_eq!(replayed["id"], "ctc_test");
    assert_eq!(replayed["call_id"], "call_test");
    assert_eq!(replayed["name"], "query");
    assert_eq!(replayed["input"], "hello");
    assert_eq!(replayed["namespace"], "dynamic_tools");
}

fn usage() -> Value {
    json!({
        "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    })
}

fn namespaced_assistant() -> Value {
    json!({
        "role": "assistant", "api": "openai-responses", "provider": "openai", "model": "gpt-5.4",
        "content": [
            {"type": "toolCall", "id": "call_function|fc_test", "name": "lookup",
                "arguments": {"value": "hello"}, "namespace": "dynamic_tools"},
            {"type": "toolCall", "id": "call_custom|ctc_test", "name": "query",
                "arguments": {"input": "hello"}, "namespace": "dynamic_tools"},
        ],
        "usage": usage(), "stopReason": "toolUse", "timestamp": 1,
    })
}

#[tokio::test]
async fn drops_namespaces_when_the_target_cannot_replay_their_load_items() {
    let mut azure = model_value(&builtin("openai", "gpt-5.4"));
    azure["provider"] = json!("azure");
    let mut gpt_5_2 = model_value(&builtin("openai", "gpt-5.4"));
    gpt_5_2["id"] = json!("gpt-5.2");
    gpt_5_2["name"] = json!("GPT-5.2");
    let mut spark = model_value(&builtin("openai", "gpt-5.4"));
    spark["api"] = json!("openai-codex-responses");
    spark["provider"] = json!("openai-codex");
    spark["id"] = json!("gpt-5.3-codex-spark");
    spark["name"] = json!("GPT-5.3 Codex Spark");
    for model in [model(gpt_5_2), model(azure), model(spark)] {
        let outcome = run_responses(
            &model,
            transcript(&[user("hi"), namespaced_assistant()]),
            json!({"apiKey": "test"}),
            Script::constant(|| Reply::sse("data: [DONE]\n\n")),
        )
        .await;
        let function_call = replay_input(&outcome, "function_call");
        let custom = replay_input(&outcome, "custom_tool_call");
        assert!(
            function_call
                .as_ref()
                .is_some_and(|item| item.get("namespace").is_none()),
            "{}",
            model.id
        );
        if let Some(custom) = custom {
            assert!(custom.get("namespace").is_none(), "{}", model.id);
        }
    }
}

#[tokio::test]
async fn does_not_add_a_namespace_to_ordinary_function_calls() {
    let assistant = json!({
        "role": "assistant", "api": "openai-responses", "provider": "openai", "model": "gpt-5.4",
        "content": [{"type": "toolCall", "id": "call_test|fc_test", "name": "lookup", "arguments": {"value": "hello"}}],
        "usage": usage(), "stopReason": "toolUse", "timestamp": 1,
    });
    let outcome = run_responses(
        &gpt_5_4(),
        transcript(&[user("hi"), assistant]),
        json!({"apiKey": "test"}),
        Script::constant(|| Reply::sse("data: [DONE]\n\n")),
    )
    .await;
    let replayed = replay_input(&outcome, "function_call").expect("function_call");
    assert!(replayed.get("namespace").is_none());
}

fn edit_events(arguments: &str) -> Vec<Value> {
    vec![
        json!({"type": "response.output_item.added", "item": {
            "type": "function_call", "id": "fc_test", "call_id": "call_test", "name": "edit", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "delta": "{\"path\":\"README.md\""}),
        json!({"type": "response.function_call_arguments.delta", "delta": ",\"content\":\"updated\"}"}),
        json!({"type": "response.function_call_arguments.done", "arguments": arguments}),
        json!({"type": "response.output_item.done", "item": {
            "type": "function_call", "id": "fc_test", "call_id": "call_test", "name": "edit", "arguments": arguments}}),
        json!({"type": "response.completed", "sequence_number": 5, "response": {"id": "resp_test", "status": "completed"}}),
    ]
}

#[tokio::test]
async fn removes_partial_json_from_persisted_tool_call_blocks_at_output_item_done() {
    let arguments = "{\"path\":\"README.md\",\"content\":\"updated\"}";
    let outcome = run_responses(
        &gpt_5_4(),
        hi(),
        json!({"apiKey": "test"}),
        sse_events(edit_events(arguments)),
    )
    .await;
    let content = outcome.message["content"].as_array().expect("content");
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "toolCall");
    assert_eq!(
        content[0]["arguments"],
        json!({"path": "README.md", "content": "updated"})
    );
    assert!(content[0].get("partialJson").is_none());
    let end = outcome
        .events
        .iter()
        .map(|event| serde_json::to_value(event).expect("event"))
        .find(|event| event["type"] == "toolcall_end")
        .expect("toolcall_end");
    assert!(end["toolCall"].get("partialJson").is_none());
}

#[tokio::test]
async fn marks_malformed_final_arguments_instead_of_keeping_the_parsed_prefix() {
    let arguments = "{\"path\":\"README.md\",\"content\":\"updated\",\"mode\":.5}";
    let outcome = run_responses(
        &gpt_5_4(),
        hi(),
        json!({"apiKey": "test"}),
        sse_events(edit_events(arguments)),
    )
    .await;
    let call = &outcome.message["content"][0];
    assert_eq!(call["arguments"], json!({}));
    assert!(
        call["argumentsError"]
            .as_str()
            .expect("argumentsError")
            .ends_with(&format!("Received arguments:\n{arguments}"))
    );
}

async fn cache_key(mode: Option<&str>, retention: Option<&str>) -> Option<Value> {
    let compat = mode.map_or_else(|| json!({}), |mode| json!({"promptCacheKeyMode": mode}));
    let model = model(json!({
        "id": "test-model", "name": "Test Model", "api": "openai-responses", "provider": "test-proxy",
        "baseUrl": "https://proxy.example.com/v1", "compat": compat, "contextWindow": 128000, "maxTokens": 4096,
    }));
    let mut options = json!({"apiKey": "test-key", "sessionId": "session-123"});
    if let Some(retention) = retention {
        options["cacheRetention"] = json!(retention);
    }
    let script = Script::constant(|| {
        Reply::sse(
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
        )
    });
    let context = transcript(&[user("hello")]);
    run_responses(&model, context, options, script)
        .await
        .payload
        .get("prompt_cache_key")
        .cloned()
}

#[tokio::test]
async fn preserves_the_existing_default_behavior() {
    assert_eq!(cache_key(None, None).await, Some(json!("session-123")));
}

#[tokio::test]
async fn emits_the_key_when_enabled() {
    assert_eq!(
        cache_key(Some("enabled"), None).await,
        Some(json!("session-123"))
    );
}

#[tokio::test]
async fn omits_the_key_when_disabled() {
    assert_eq!(cache_key(Some("disabled"), None).await, None);
}

#[tokio::test]
async fn lets_cache_retention_none_override_enabled_mode() {
    assert_eq!(cache_key(Some("enabled"), Some("none")).await, None);
}

#[tokio::test]
async fn replays_function_and_custom_tool_calls_with_the_status_the_api_returned() {
    let model = builtin("openai-codex", "gpt-6.2-sol");
    let tool: pixy_ai::types::Tool = serde_json::from_value(json!({
        "name": "codemode", "description": "Run code",
        "parameters": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]},
        "constrainedSampling": {"type": "grammar", "variants": {"openai_lark": "start: /.+/"}},
    }))
    .expect("tool");
    let assistant = json!({
        "role": "assistant", "api": model.api, "provider": model.provider, "model": model.id,
        "content": [
            {"type": "toolCall", "id": "call_1|fc_1", "name": "read", "arguments": {"path": "calc.py"}},
            {"type": "toolCall", "id": "call_2|ctc_2", "name": "codemode", "arguments": {"code": "text(1)"}},
        ],
        "usage": usage(), "stopReason": "toolUse", "timestamp": 2,
    });
    let result = |id: &str, name: &str| {
        json!({"role": "toolResult", "toolCallId": id, "toolName": name,
            "content": [{"type": "text", "text": "ok"}], "isError": false, "timestamp": 3})
    };
    let context = context(
        vec![
            message(json!({"role": "user", "content": "Use the tools.", "timestamp": 1})),
            message(assistant),
            message(result("call_1|fc_1", "read")),
            message(result("call_2|ctc_2", "codemode")),
        ],
        vec![Arc::new(tool)],
    );
    let outcome = run_responses(
        &model,
        context,
        json!({"apiKey": "test"}),
        Script::constant(|| Reply::sse("data: [DONE]\n\n")),
    )
    .await;
    let input = outcome.payload["input"].as_array().expect("input");
    assert!(
        input.contains(&json!({
            "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read",
            "arguments": "{\"path\":\"calc.py\"}", "status": "completed",
        })),
        "{input:?}"
    );
    assert!(
        input.contains(&json!({
            "type": "custom_tool_call", "id": "ctc_2", "call_id": "call_2", "name": "codemode",
            "input": "text(1)", "status": "completed",
        })),
        "{input:?}"
    );
}

async fn usage_limit_error(reply: Reply) -> String {
    let model = model(json!({
        "id": "gpt-5-mini", "name": "GPT-5 Mini", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "reasoning": true, "contextWindow": 400000, "maxTokens": 128000,
    }));
    let reply = std::sync::Mutex::new(Some(reply));
    let script = Script::new(move |_, _| reply.lock().expect("reply").take().expect("one request"));
    let outcome = run_responses(
        &model,
        hi(),
        json!({"apiKey": "test", "maxRetries": 0}),
        script,
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "error");
    outcome.message["errorMessage"]
        .as_str()
        .expect("error message")
        .to_owned()
}

#[tokio::test]
async fn links_to_chatgpt_usage_when_the_request_is_rejected() {
    let error = json!({"error": {
        "code": "subscription_sharing_usage_limit_exceeded", "message": "Usage limit reached.",
        "type": "rate_limit_error"}});
    let text = usage_limit_error(
        Reply::with_status(429, error.to_string()).header("content-type", "application/json"),
    )
    .await;
    assert!(
        text.contains("subscription_sharing_usage_limit_exceeded"),
        "{text}"
    );
    assert!(
        text.contains("Check your ChatGPT usage: https://chatgpt.com/settings/usage"),
        "{text}"
    );
}

#[tokio::test]
async fn links_to_chatgpt_usage_when_the_stream_fails() {
    let event = json!({
        "type": "response.failed", "sequence_number": 0,
        "response": {"id": "resp_failed", "status": "failed", "error": {
            "code": "subscription_sharing_usage_limit_exceeded", "message": "Usage limit reached."}},
    });
    let text = usage_limit_error(Reply::sse(format!(
        "event: response.failed\ndata: {event}\n\n"
    )))
    .await;
    assert!(
        text.contains("subscription_sharing_usage_limit_exceeded: Usage limit reached."),
        "{text}"
    );
    assert!(
        text.contains("Check your ChatGPT usage: https://chatgpt.com/settings/usage"),
        "{text}"
    );
}
