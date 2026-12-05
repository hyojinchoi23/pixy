use pixy_ai::types::TranscriptContext;
use serde_json::{Value, json};

use crate::{
    completions_support::{
        assert_subset, builtin, levels, local_model, model_value, ok_script, run_simple, sse,
    },
    provider_support::{Script, context, message, model},
};

fn gpt_4o_mini(extra: Value) -> pixy_ai::types::Model {
    let mut value = model_value(&builtin("openai", "gpt-4o-mini"));
    value["api"] = json!("openai-completions");
    value.as_object_mut().expect("model").remove("compat");
    for (key, item) in extra.as_object().into_iter().flatten() {
        value[key] = item.clone();
    }
    model(value)
}

fn ping_tool() -> Value {
    json!({
        "name": "ping", "description": "Ping tool",
        "parameters": {"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]},
    })
}

fn with_tools(text: &str, tools: Vec<Value>) -> TranscriptContext {
    let tools = tools
        .into_iter()
        .map(|tool| {
            std::sync::Arc::new(serde_json::from_value::<pixy_ai::types::Tool>(tool).expect("tool"))
        })
        .collect();
    context(
        vec![message(
            json!({"role": "user", "content": text, "timestamp": 1}),
        )],
        tools,
    )
}

fn hi() -> TranscriptContext {
    with_tools("Hi", vec![])
}

async fn params(model: &pixy_ai::types::Model, context: TranscriptContext, extra: Value) -> Value {
    run_simple(model, context, extra, ok_script()).await.payload
}

async fn with_chunks(
    model: &pixy_ai::types::Model,
    context: TranscriptContext,
    chunks: Vec<Value>,
) -> crate::completions_support::Outcome {
    run_simple(
        model,
        context,
        json!({}),
        Script::constant(move || sse(chunks.clone())),
    )
    .await
}

fn finish_chunk(delta: Value, finish: &str, usage: Option<Value>) -> Value {
    let mut chunk = json!({"choices": [{"delta": delta, "finish_reason": finish}]});
    if let Some(usage) = usage {
        chunk["usage"] = usage;
    }
    chunk
}

fn usage(prompt: i64, completion: i64, reasoning: i64) -> Value {
    json!({
        "prompt_tokens": prompt, "completion_tokens": completion,
        "prompt_tokens_details": {"cached_tokens": 0},
        "completion_tokens_details": {"reasoning_tokens": reasoning},
    })
}

#[tokio::test]
async fn forwards_tool_choice_from_simple_options_to_payload() {
    let params = params(
        &gpt_4o_mini(json!({})),
        with_tools("Call ping with ok=true", vec![ping_tool()]),
        json!({"toolChoice": "required"}),
    )
    .await;
    assert_eq!(params["tool_choice"], "required");
    assert!(
        params["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty())
    );
}

#[tokio::test]
async fn includes_tool_choice_when_no_tools_are_provided() {
    let params = params(
        &gpt_4o_mini(json!({})),
        with_tools("Summarize the conversation", vec![]),
        json!({"toolChoice": "none"}),
    )
    .await;
    assert_eq!(params["tool_choice"], "none");
    assert!(params.get("tools").is_none());
}

#[tokio::test]
async fn omits_strict_when_compat_disables_strict_mode() {
    let params = params(
        &gpt_4o_mini(json!({"compat": {"supportsStrictMode": false}})),
        with_tools("Call ping with ok=true", vec![ping_tool()]),
        json!({}),
    )
    .await;
    let function = params["tools"][0]["function"]
        .as_object()
        .expect("function");
    assert!(!function.contains_key("strict"));
}

fn strict_tool() -> Value {
    json!({
        "name": "ping", "description": "Ping tool",
        "parameters": {
            "type": "object",
            "properties": {"required": {"type": "string"}, "optional": {"type": "string"}},
            "required": ["required"],
        },
        "constrainedSampling": {"type": "json_schema", "strict": "prefer"},
    })
}

#[tokio::test]
async fn defaults_unknown_open_ai_compatible_endpoints_to_non_strict_tools() {
    let model = local_model(json!({"id": "local-model", "name": "Local Model"}));
    let params = params(
        &model,
        with_tools("Call ping", vec![strict_tool()]),
        json!({}),
    )
    .await;
    let function = &params["tools"][0]["function"];
    assert!(function.get("strict").is_none());
    assert_eq!(function["parameters"]["required"], json!(["required"]));
}

#[tokio::test]
async fn preserves_strict_tools_for_capable_built_in_chat_completions_models() {
    let model = builtin("deepseek", "deepseek-v4-pro");
    assert_eq!(model_value(&model)["compat"]["supportsStrictMode"], true);
    let params = params(
        &model,
        with_tools("Call ping", vec![strict_tool()]),
        json!({}),
    )
    .await;
    let function = &params["tools"][0]["function"];
    assert_eq!(function["strict"], true);
    assert_eq!(
        function["parameters"]["required"],
        json!(["required", "optional"])
    );
}

#[tokio::test]
async fn sends_non_strict_tools_to_groq() {
    let params = params(
        &builtin("groq", "openai/gpt-oss-20b"),
        with_tools("Call ping", vec![strict_tool()]),
        json!({}),
    )
    .await;
    let function = &params["tools"][0]["function"];
    assert!(function.get("strict").is_none());
    assert_eq!(function["parameters"]["required"], json!(["required"]));
}

#[tokio::test]
async fn keeps_normal_reasoning_effort_for_groq_models_without_compat_mapping() {
    let params = params(
        &builtin("groq", "openai/gpt-oss-20b"),
        hi(),
        json!({"reasoning": "medium"}),
    )
    .await;
    assert_eq!(params["reasoning_effort"], "medium");
}

#[tokio::test]
async fn sends_later_system_messages_in_place_for_deepseek_flash_but_not_v4_pro() {
    let context = pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "first",
            "messages": [
                {"role": "user", "content": "hi", "timestamp": 1},
                {"role": "system", "content": "second", "timestamp": 2},
                {"role": "user", "content": "again", "timestamp": 3}
            ],
        }))
        .expect("context"),
    );
    let flash = params(
        &builtin("deepseek", "deepseek-flash"),
        context.clone(),
        json!({}),
    )
    .await;
    let pro = params(&builtin("deepseek", "deepseek-v4-pro"), context, json!({})).await;
    assert_eq!(
        flash["messages"],
        json!([
            {"role": "system", "content": "first"},
            {"role": "user", "content": "hi"},
            {"role": "system", "content": "second"},
            {"role": "user", "content": "again"},
        ])
    );
    assert_eq!(
        pro["messages"],
        json!([
            {"role": "system", "content": "first\n\nsecond"},
            {"role": "user", "content": "hi"},
            {"role": "user", "content": "again"},
        ])
    );
}

#[tokio::test]
async fn enables_tool_stream_for_supported_z_ai_models_with_tools() {
    let params = params(
        &builtin("zai", "glm-5.2"),
        with_tools("Call ping with ok=true", vec![ping_tool()]),
        json!({}),
    )
    .await;
    assert_eq!(params["tool_stream"], true);
}

#[test]
fn stores_z_ai_tool_stream_support_in_model_compat_metadata() {
    for id in ["glm-4.7", "glm-5-turbo", "glm-5.2"] {
        assert_eq!(
            model_value(&builtin("zai", id))["compat"]["zaiToolStream"],
            true,
            "{id}"
        );
    }
}

#[test]
fn stores_z_ai_effort_metadata() {
    for id in ["glm-5.2", "glm-5.2-highspeed"] {
        let value = model_value(&builtin("zai", id));
        assert_eq!(value["compat"]["supportsReasoningEffort"], true, "{id}");
        assert_eq!(
            value["thinkingLevelMap"],
            json!({"off": "none", "minimal": null, "low": null, "medium": null, "high": "high", "xhigh": null, "max": "max"}),
            "{id}"
        );
    }
    for provider in ["zai", "zai-coding-cn"] {
        let value = model_value(&builtin(provider, "glm-5.3"));
        assert_eq!(
            value["compat"]["supportsReasoningEffort"], true,
            "{provider}"
        );
        assert_eq!(
            value["thinkingLevelMap"],
            json!({"off": null, "minimal": null, "low": "low", "medium": null, "high": "high", "xhigh": null, "max": "max"}),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn maps_z_ai_glm_5_2_thinking_levels_to_reasoning_effort() {
    for (reasoning, effort) in [
        ("low", "high"),
        ("medium", "high"),
        ("high", "high"),
        ("max", "max"),
    ] {
        let params = params(
            &builtin("zai", "glm-5.2"),
            hi(),
            json!({"reasoning": reasoning}),
        )
        .await;
        assert_eq!(
            params["thinking"],
            json!({"type": "enabled", "clear_thinking": false}),
            "{reasoning}"
        );
        assert_eq!(params["reasoning_effort"], effort, "{reasoning}");
    }
}

fn usage_zero() -> Value {
    json!({
        "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    })
}

fn read_replay(provider: &str, model_id: &str, content: Value) -> TranscriptContext {
    context(
        vec![
            message(json!({"role": "user", "content": "Read README.md", "timestamp": 1})),
            message(json!({
                "role": "assistant", "api": "openai-completions", "provider": provider, "model": model_id,
                "content": content, "usage": usage_zero(), "stopReason": "toolUse", "timestamp": 2,
            })),
            message(json!({
                "role": "toolResult", "toolCallId": "call_1", "toolName": "read",
                "content": [{"type": "text", "text": "contents"}], "isError": false, "timestamp": 3,
            })),
            message(json!({"role": "user", "content": "Continue", "timestamp": 4})),
        ],
        vec![],
    )
}

#[tokio::test]
async fn preserves_z_ai_thinking_when_replaying_reasoning_content() {
    let params = params(
        &builtin("zai", "glm-5.2"),
        read_replay(
            "zai", "glm-5.2",
            json!([
                {"type": "thinking", "thinking": "prior reasoning", "thinkingSignature": "reasoning_content"},
                {"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "README.md"}},
            ]),
        ),
        json!({"reasoning": "high"}),
    )
    .await;
    let replayed = params["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant");
    assert_eq!(replayed["reasoning_content"], "prior reasoning");
    assert_eq!(
        params["thinking"],
        json!({"type": "enabled", "clear_thinking": false})
    );
}

#[tokio::test]
async fn omits_z_ai_glm_5_2_reasoning_effort_when_thinking_is_off() {
    let params = params(&builtin("zai", "glm-5.2"), hi(), json!({})).await;
    assert_eq!(params["thinking"], json!({"type": "disabled"}));
    assert!(params.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn respects_explicit_z_ai_tool_stream_compat_override() {
    let mut value = model_value(&builtin("zai", "glm-5.2"));
    value["compat"]["zaiToolStream"] = json!(true);
    let params = params(
        &model(value),
        with_tools("Call ping with ok=true", vec![ping_tool()]),
        json!({}),
    )
    .await;
    assert_eq!(params["tool_stream"], true);
}

#[tokio::test]
async fn omits_tool_stream_when_no_tools_are_provided() {
    let params = params(&builtin("zai", "glm-5.2"), hi(), json!({})).await;
    assert!(params.get("tool_stream").is_none());
}

#[tokio::test]
async fn maps_non_standard_provider_finish_reason_values_to_stop_reason_error() {
    let outcome = with_chunks(
        &builtin("zai", "glm-5.2"),
        hi(),
        vec![
            json!({"choices": [{"delta": {"content": "partial"}, "finish_reason": null}]}),
            finish_chunk(json!({}), "network_error", Some(usage(1, 1, 0))),
        ],
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "error");
    assert_eq!(
        outcome.message["errorMessage"],
        "Provider finish_reason: network_error"
    );
}

fn text(content: &str) -> Value {
    json!({"id": "chatcmpl-test", "choices": [{"delta": {"content": content}, "finish_reason": null}]})
}

#[tokio::test]
async fn ignores_null_stream_chunks_from_open_ai_compatible_providers() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Reply with exactly OK", vec![]),
        vec![
            Value::Null,
            text("OK"),
            json!({"id": "chatcmpl-test", "choices": [{"delta": {}, "finish_reason": "stop"}], "usage": usage(3, 1, 0)}),
        ],
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "stop");
    assert!(
        outcome
            .message
            .get("errorMessage")
            .is_none_or(Value::is_null)
    );
    assert_eq!(outcome.message["responseId"], "chatcmpl-test");
    assert_eq!(outcome.message["usage"]["totalTokens"], 4);
    assert_eq!(
        outcome.message["content"],
        json!([{"type": "text", "text": "OK"}])
    );
}

#[tokio::test]
async fn errors_when_a_stream_ends_after_only_null_finish_reason_chunks() {
    let chunk = json!({"id": "chatcmpl-truncated", "choices": [{"delta": {"content": "partial answer"}, "finish_reason": null}]});
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Reply with a longer sentence", vec![]),
        vec![chunk.clone(), chunk],
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "error");
    assert_eq!(
        outcome.message["errorMessage"],
        "Stream ended without finish_reason"
    );
}

#[tokio::test]
async fn accepts_streams_without_finish_reason_when_compat_disables_it() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({"compat": {"supportsFinishReason": false}})),
        with_tools("Reply with a complete answer", vec![]),
        vec![json!({
            "id": "chatcmpl-no-finish-reason",
            "choices": [{"delta": {"content": "complete answer"}, "finish_reason": null}],
        })],
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "stop");
    assert!(
        outcome
            .message
            .get("errorMessage")
            .is_none_or(Value::is_null)
    );
    assert_eq!(
        outcome.message["content"],
        json!([{"type": "text", "text": "complete answer"}])
    );
}

fn read_tool() -> Value {
    json!({
        "name": "read", "description": "Read a file",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]},
    })
}

#[tokio::test]
async fn ignores_empty_custom_objects_on_function_tool_call_deltas() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Read README.md", vec![read_tool()]),
        vec![json!({
            "id": "chatcmpl-empty-custom",
            "choices": [{"delta": {"tool_calls": [{
                "index": 0, "id": "call_1", "type": "function",
                "function": {"name": "read", "arguments": "{\"path\":\"README.md\"}"}, "custom": {},
            }]}, "finish_reason": "tool_calls"}],
        })],
    )
    .await;
    assert_eq!(
        outcome.message["content"],
        json!([{"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "README.md"}}])
    );
}

fn tool_delta(calls: Value, finish: Option<&str>, usage: Option<Value>) -> Value {
    let mut chunk = json!({
        "id": "chatcmpl-kimi-bad-stream",
        "choices": [{"delta": {"tool_calls": calls}, "finish_reason": finish}],
    });
    if let Some(usage) = usage {
        chunk["usage"] = usage;
    }
    chunk
}

#[tokio::test]
async fn coalesces_tool_call_deltas_by_stable_index_when_provider_mutates_ids_mid_stream() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Read README.md", vec![read_tool()]),
        vec![
            tool_delta(
                json!([{"index": 0, "id": "functions.read:0", "type": "function",
                "function": {"name": "read", "arguments": ""}}]),
                None,
                None,
            ),
            tool_delta(
                json!([{"index": 0, "id": "chatcmpl-tool-a", "type": "function",
                "function": {"name": null, "arguments": "{\"path\":\"README"}}]),
                None,
                None,
            ),
            tool_delta(
                json!([{"index": 0, "id": "chatcmpl-tool-b", "type": "function",
                "function": {"name": null, "arguments": ".md\"}"}}]),
                Some("tool_calls"),
                Some(usage(10, 5, 0)),
            ),
        ],
    )
    .await;
    let indexes: Vec<u64> = outcome
        .events
        .iter()
        .filter_map(|event| match event {
            pixy_ai::types::AssistantMessageEvent::ToolCallStart { content_index, .. }
            | pixy_ai::types::AssistantMessageEvent::ToolCallDelta { content_index, .. }
            | pixy_ai::types::AssistantMessageEvent::ToolCallEnd { content_index, .. } => {
                Some(*content_index as u64)
            }
            _ => None,
        })
        .collect();
    assert_eq!(outcome.message["stopReason"], "toolUse");
    assert_eq!(indexes, [0, 0, 0, 0, 0]);
    let content = outcome.message["content"].as_array().expect("content");
    assert_eq!(content.len(), 1);
    let call = &content[0];
    assert_eq!(call["type"], "toolCall");
    assert_eq!(call["id"], "functions.read:0");
    assert_eq!(call["name"], "read");
    assert_eq!(call["arguments"], json!({"path": "README.md"}));
    assert!(call.get("streamIndex").is_none());
    assert!(call.get("partialArgs").is_none());
}

#[tokio::test]
async fn accumulates_mixed_content_reasoning_and_parallel_tool_call_deltas_independently() {
    let tools = vec![
        read_tool(),
        json!({"name": "grep", "description": "Search a file", "parameters": {"type": "object",
            "properties": {"pattern": {"type": "string"}, "path": {"type": "string"}}, "required": ["pattern", "path"]}}),
        json!({"name": "list", "description": "List a directory", "parameters": {"type": "object",
            "properties": {"path": {"type": "string"}}, "required": ["path"]}}),
        json!({"name": "write", "description": "Write a file", "parameters": {"type": "object",
            "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}}),
    ];
    let chunk = |delta: Value, finish: Option<&str>, usage: Option<Value>| {
        let mut chunk = json!({
            "id": "chatcmpl-mixed-deltas",
            "choices": [{"delta": delta, "finish_reason": finish}],
        });
        if let Some(usage) = usage {
            chunk["usage"] = usage;
        }
        chunk
    };
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Think, answer, and use tools.", tools),
        vec![
            chunk(json!({
                "content": "answer 1", "reasoning_content": "think 1",
                "tool_calls": [
                    {"index": 0, "id": "tc_read_initial", "type": "function", "function": {"name": "read", "arguments": "{\"path\":\"README"}},
                    {"index": 1, "id": "tc_grep_initial", "type": "function", "function": {"name": "grep", "arguments": "{\"pattern\":\"TODO"}},
                    {"id": "tc_list_no_index", "type": "function", "function": {"name": "list", "arguments": "{\"path\":\"packages"}},
                    {"id": "tc_write_no_index", "type": "function", "function": {"name": "write", "arguments": "{\"path\":\"out"}},
                ],
            }), None, None),
            chunk(json!({
                "content": " answer 2",
                "tool_calls": [
                    {"index": 1, "id": "tc_grep_changed", "type": "function", "function": {"arguments": "\",\"path\":\"src"}},
                    {"id": "tc_write_no_index", "type": "function", "function": {"arguments": ".txt\",\"content\":\"ok\"}"}},
                    {"id": "tc_list_no_index", "type": "function", "function": {"arguments": "/ai\"}"}},
                ],
            }), None, None),
            chunk(json!({
                "content": "\n", "reasoning_content": " think 2",
                "tool_calls": [
                    {"index": 0, "id": "tc_read_changed", "type": "function", "function": {"arguments": ".md\"}"}},
                    {"index": 1, "type": "function", "function": {"arguments": "\"}"}},
                ],
            }), Some("tool_calls"), Some(usage(10, 8, 2))),
        ],
    )
    .await;
    let counts = |kind: &str| {
        outcome
            .events
            .iter()
            .filter(|event| serde_json::to_value(event).expect("event")["type"] == kind)
            .count()
    };
    assert_eq!(outcome.message["stopReason"], "toolUse");
    assert_eq!(counts("text_start"), 1);
    assert_eq!(counts("text_delta"), 3);
    assert_eq!(counts("text_end"), 1);
    assert_eq!(counts("thinking_start"), 1);
    assert_eq!(counts("thinking_delta"), 2);
    assert_eq!(counts("thinking_end"), 1);
    assert_eq!(counts("toolcall_start"), 4);
    assert_eq!(counts("toolcall_end"), 4);
    let content = outcome.message["content"].as_array().expect("content");
    assert_eq!(content.len(), 6);
    assert_eq!(
        content[0],
        json!({"type": "thinking", "thinking": "think 1 think 2", "thinkingSignature": "reasoning_content"})
    );
    assert_eq!(
        content[1],
        json!({"type": "text", "text": "answer 1 answer 2\n"})
    );
    for (index, (id, name, arguments)) in [
        ("tc_read_initial", "read", json!({"path": "README.md"})),
        (
            "tc_grep_initial",
            "grep",
            json!({"pattern": "TODO", "path": "src"}),
        ),
        ("tc_list_no_index", "list", json!({"path": "packages/ai"})),
        (
            "tc_write_no_index",
            "write",
            json!({"path": "out.txt", "content": "ok"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let call = &content[index + 2];
        assert_eq!(call["type"], "toolCall");
        assert_eq!(call["id"], id);
        assert_eq!(call["name"], name);
        assert_eq!(call["arguments"], arguments);
        assert!(call.get("streamIndex").is_none());
        assert!(call.get("partialArgs").is_none());
    }
}

async fn first_instruction_role(model: &pixy_ai::types::Model) -> String {
    let context = pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "Follow instructions.",
            "messages": [{"role": "user", "content": "Hi", "timestamp": 1}],
        }))
        .expect("context"),
    );
    let payload = params(model, context, json!({})).await;
    payload["messages"][0]["role"]
        .as_str()
        .expect("role")
        .to_owned()
}

#[tokio::test]
async fn keeps_developer_messages_for_open_ai_reasoning_model_instructions() {
    let mut value = model_value(&builtin("openai", "gpt-5.5"));
    value["api"] = json!("openai-completions");
    value.as_object_mut().expect("model").remove("compat");
    assert_eq!(first_instruction_role(&model(value)).await, "developer");
}

#[tokio::test]
async fn uses_system_messages_for_reasoning_model_instructions_on_other_open_ai_compatible_hosts() {
    let azure_url = "https://my-resource.openai.azure.com/openai/v1";
    let mut azure_deepseek = model_value(&builtin("azure", "deepseek-v4-pro"));
    azure_deepseek["baseUrl"] = json!(azure_url);
    let models = vec![
        builtin("groq", "qwen/qwen3.8-27b"),
        local_model(json!({"id": "qwen3.8-27b", "name": "Qwen3.8 27B"})),
        builtin("openrouter", "deepseek/deepseek-v4-pro"),
        builtin("openrouter", "openai/gpt-5.2-codex"),
        builtin("openrouter", "anthropic/claude-fable-5.1:batch"),
        model(azure_deepseek),
        local_model(json!({
            "id": "gpt-5.5", "name": "GPT-5.5", "provider": "my-azure", "baseUrl": azure_url,
        })),
    ];
    for model in models {
        assert_eq!(model.api, "openai-completions", "{}", model.id);
        assert!(model.reasoning, "{}", model.id);
        assert_eq!(
            first_instruction_role(&model).await,
            "system",
            "{}",
            model.id
        );
    }
}

#[test]
fn stores_open_router_kimi_k2_6_reasoning_replay_compat_in_built_in_metadata() {
    let value = model_value(&builtin("openrouter", "moonshotai/kimi-k2.6"));
    assert_eq!(
        value["compat"]["requiresReasoningContentOnAssistantMessages"],
        true
    );
}

#[test]
fn stores_xiaomi_mimo_reasoning_replay_compat_in_built_in_metadata() {
    for provider in [
        "xiaomi",
        "xiaomi-token-plan-cn",
        "xiaomi-token-plan-ams",
        "xiaomi-token-plan-sgp",
    ] {
        let compat = &model_value(&builtin(provider, "mimo-v2.6-pro"))["compat"];
        assert_eq!(
            compat["requiresReasoningContentOnAssistantMessages"], true,
            "{provider}"
        );
        assert_eq!(compat["thinkingFormat"], "deepseek", "{provider}");
        assert!(
            compat.get("maxTokensField").is_none_or(Value::is_null),
            "{provider}"
        );
        assert!(
            compat
                .get("supportsDeveloperRole")
                .is_none_or(Value::is_null),
            "{provider}"
        );
    }
}

#[test]
fn stores_qwen_token_plan_reasoning_replay_compat_in_built_in_metadata() {
    for provider in [
        "qwen-token-plan",
        "qwen-token-plan-cn",
        "qwen-token-plan-individual",
        "qwen-token-plan-individual-cn",
    ] {
        let compat = &model_value(&builtin(provider, "qwen3.7-max"))["compat"];
        assert_eq!(compat["thinkingFormat"], "qwen", "{provider}");
        assert!(
            compat
                .get("requiresReasoningContentOnAssistantMessages")
                .is_none_or(Value::is_null)
        );
        assert_eq!(compat["supportsStore"], false, "{provider}");
    }
}

#[tokio::test]
async fn replays_xiaomi_mimo_assistant_tool_calls_with_empty_reasoning_content_when_thinking_is_missing()
 {
    let params = params(
        &builtin("xiaomi", "mimo-v2.6-pro"),
        read_replay(
            "xiaomi", "mimo-v2.6-pro",
            json!([{"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "README.md"}}]),
        ),
        json!({"reasoning": "high"}),
    )
    .await;
    let replayed = params["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant");
    assert_subset(
        replayed,
        &json!({"role": "assistant", "reasoning_content": ""}),
        "assistant",
    );
    assert_eq!(params["thinking"], json!({"type": "enabled"}));
    assert!(params.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn normalizes_open_code_go_reasoning_deltas_to_reasoning_content_for_replay() {
    let mut value = model_value(&builtin("opencode-go", "kimi-k3"));
    value["api"] = json!("openai-completions");
    value.as_object_mut().expect("model").remove("compat");
    let model = model(value);
    let outcome = with_chunks(
        &model,
        with_tools("Use reasoning.", vec![]),
        vec![json!({
            "id": "chatcmpl-opencode-go-reasoning",
            "choices": [{"delta": {"reasoning": "think", "content": "answer"}, "finish_reason": "stop"}],
        })],
    )
    .await;
    assert_eq!(
        outcome.message["content"],
        json!([
            {"type": "thinking", "thinking": "think", "thinkingSignature": "reasoning_content"},
            {"type": "text", "text": "answer"},
        ])
    );
    let replay = context(
        vec![
            message(outcome.message),
            message(json!({"role": "user", "content": "Continue."})),
        ],
        vec![],
    );
    let follow_up = run_simple(&model, replay, json!({}), ok_script()).await;
    assert_eq!(
        follow_up.request().body["messages"][0],
        json!({"role": "assistant", "content": "answer", "reasoning_content": "think"})
    );
}

#[tokio::test]
async fn keeps_non_open_code_go_reasoning_deltas_on_the_original_reasoning_field() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Use reasoning.", vec![]),
        vec![json!({
            "id": "chatcmpl-reasoning",
            "choices": [{"delta": {"reasoning": "think"}, "finish_reason": "stop"}],
        })],
    )
    .await;
    assert_eq!(
        outcome.message["content"],
        json!([{"type": "thinking", "thinking": "think", "thinkingSignature": "reasoning"}])
    );
}

#[tokio::test]
async fn replays_open_code_go_reasoning_thinking_blocks_as_reasoning_content() {
    let mut value = model_value(&builtin("opencode-go", "kimi-k3"));
    value["api"] = json!("openai-completions");
    value.as_object_mut().expect("model").remove("compat");
    let context = context(
        vec![message(json!({
            "role": "assistant", "api": "openai-completions", "provider": "opencode-go", "model": "kimi-k3",
            "content": [
                {"type": "thinking", "thinking": "think", "thinkingSignature": "reasoning"},
                {"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "README.md"}},
            ],
            "usage": usage_zero(), "stopReason": "stop", "timestamp": 1,
        }))],
        vec![],
    );
    let params = params(&model(value), context, json!({})).await;
    let replayed = &params["messages"][0];
    assert_eq!(replayed["role"], "assistant");
    assert_eq!(replayed["reasoning_content"], "think");
    assert!(replayed.get("reasoning").is_none());
}

#[tokio::test]
async fn omits_disabled_thinking_for_moonshot_kimi_k2_7_code_models() {
    for provider in ["moonshotai", "moonshotai-cn"] {
        let params = params(&builtin(provider, "kimi-k2.7-code"), hi(), json!({})).await;
        assert!(params.get("thinking").is_none(), "{provider}");
        assert!(params.get("reasoning_effort").is_none(), "{provider}");
    }
}

#[tokio::test]
async fn keeps_disabled_thinking_for_moonshot_kimi_k2_6_when_thinking_is_off() {
    let params = params(&builtin("moonshotai-cn", "kimi-k2.6"), hi(), json!({})).await;
    assert_eq!(params["thinking"], json!({"type": "disabled"}));
    assert!(params.get("reasoning_effort").is_none());
}

async fn max_tokens_field(model: &pixy_ai::types::Model) -> Value {
    params(model, hi(), json!({"maxTokens": 123})).await
}

#[tokio::test]
async fn sends_max_tokens_for_open_code_completions_models() {
    for (provider, id) in [("opencode-go", "kimi-k3"), ("opencode", "kimi-k3")] {
        let model = builtin(provider, id);
        assert_eq!(
            model_value(&model)["compat"]["maxTokensField"],
            "max_tokens"
        );
        let params = max_tokens_field(&model).await;
        assert_eq!(params["max_tokens"].as_f64(), Some(123.0), "{provider}");
        assert!(params.get("max_completion_tokens").is_none(), "{provider}");
    }
}

#[tokio::test]
async fn sends_max_tokens_for_built_in_and_custom_deep_seek_api_models() {
    let native = [
        builtin("deepseek", "deepseek-flash"),
        builtin("deepseek", "deepseek-v4-pro"),
    ];
    for model in &native {
        assert_eq!(model_value(model)["compat"]["maxTokensField"], "max_tokens");
    }
    let custom = local_model(json!({
        "id": "custom-deepseek-model", "name": "Custom DeepSeek Model",
        "provider": "custom-deepseek", "baseUrl": "https://api.deepseek.com",
    }));
    let upper = local_model(json!({
        "id": "custom-uppercase-deepseek-model", "name": "Custom Uppercase DeepSeek Model",
        "provider": "custom-deepseek", "baseUrl": "https://API.DeepSeek.COM",
    }));
    for model in native.iter().chain([&custom, &upper]) {
        let params = max_tokens_field(model).await;
        assert_eq!(params["max_tokens"].as_f64(), Some(123.0), "{}", model.id);
        assert!(
            params.get("max_completion_tokens").is_none(),
            "{}",
            model.id
        );
    }
}

#[tokio::test]
async fn sends_max_tokens_for_z_ai_completions_models() {
    for id in ["glm-5-turbo", "glm-5.2"] {
        let model = builtin("zai", id);
        assert_eq!(
            model_value(&model)["compat"]["maxTokensField"],
            "max_tokens"
        );
        let params = max_tokens_field(&model).await;
        assert_eq!(params["max_tokens"].as_f64(), Some(123.0), "{id}");
        assert!(params.get("max_completion_tokens").is_none(), "{id}");
    }
}

#[tokio::test]
async fn omits_reasoning_effort_for_open_code_grok_build() {
    let params = params(
        &builtin("opencode", "grok-build-0.1"),
        hi(),
        json!({"reasoning": "high"}),
    )
    .await;
    assert!(params.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn does_not_double_count_reasoning_tokens_in_completion_usage() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Use reasoning.", vec![]),
        vec![json!({
            "id": "chatcmpl-reasoning-usage",
            "choices": [{"delta": {}, "finish_reason": "stop"}],
            "usage": usage(10, 33, 21),
        })],
    )
    .await;
    let usage = &outcome.message["usage"];
    assert_eq!(usage["input"], 10);
    assert_eq!(usage["output"], 33);
    assert_eq!(usage["totalTokens"], 43);
}

fn cache_usage() -> Value {
    json!({
        "prompt_tokens": 100, "completion_tokens": 5,
        "prompt_tokens_details": {"cached_tokens": 50, "cache_write_tokens": 30},
        "completion_tokens_details": {"reasoning_tokens": 0},
    })
}

fn assert_cache_usage(outcome: &crate::completions_support::Outcome) {
    let usage = &outcome.message["usage"];
    assert_eq!(usage["input"], 20);
    assert_eq!(usage["cacheRead"], 50);
    assert_eq!(usage["cacheWrite"], 30);
    assert_eq!(usage["totalTokens"], 105);
}

#[tokio::test]
async fn preserves_prompt_tokens_details_cache_read_write_fields_from_chunk_usage() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Reply with exactly OK", vec![]),
        vec![
            json!({"id": "chatcmpl-cache-write", "choices": [{"delta": {"content": "OK"}, "finish_reason": null}]}),
            json!({"id": "chatcmpl-cache-write", "choices": [{"delta": {}, "finish_reason": "stop"}], "usage": cache_usage()}),
        ],
    )
    .await;
    assert_cache_usage(&outcome);
}

#[tokio::test]
async fn preserves_prompt_tokens_details_cache_read_write_fields_from_choice_usage_fallback() {
    let outcome = with_chunks(
        &gpt_4o_mini(json!({})),
        with_tools("Reply with exactly OK", vec![]),
        vec![
            json!({"id": "chatcmpl-cache-write-choice", "choices": [{"delta": {"content": "OK"}, "finish_reason": null}]}),
            json!({"id": "chatcmpl-cache-write-choice", "choices": [{
                "delta": {}, "finish_reason": "stop", "usage": cache_usage()}]}),
        ],
    )
    .await;
    assert_cache_usage(&outcome);
}

#[tokio::test]
async fn reads_top_level_reasoning_tokens_when_completion_tokens_details_has_none() {
    let outcome = with_chunks(
        &builtin("github-copilot", "gemini-4-argon"),
        with_tools("Reply with exactly OK", vec![]),
        vec![
            json!({"id": "chatcmpl-copilot-reasoning", "choices": [{"delta": {"content": "OK"}, "finish_reason": null}]}),
            json!({"id": "chatcmpl-copilot-reasoning", "choices": [{"delta": {}, "finish_reason": "stop"}], "usage": {
                "prompt_tokens": 10, "completion_tokens": 40,
                "prompt_tokens_details": {"cached_tokens": 0}, "reasoning_tokens": 30}}),
        ],
    )
    .await;
    assert_eq!(outcome.message["usage"]["reasoning"], 30);
    assert_eq!(outcome.message["usage"]["output"], 40);
}

#[tokio::test]
async fn sends_reasoning_effort_for_git_hub_copilot_completions_models_with_effort_levels() {
    let model = builtin("github-copilot", "gemini-4-argon");
    for level in ["low", "high"] {
        let params = params(&model, hi(), json!({"reasoning": level})).await;
        assert_eq!(params["reasoning_effort"], level);
    }
}

#[tokio::test]
async fn uses_open_router_reasoning_object_instead_of_reasoning_effort() {
    let params = params(
        &builtin("openrouter", "deepseek/deepseek-r1-0528"),
        hi(),
        json!({"reasoning": "high"}),
    )
    .await;
    assert_eq!(params["reasoning"], json!({"effort": "high"}));
    assert!(params.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn uses_configurable_chat_template_boolean_thinking_kwargs() {
    let model = local_model(json!({
        "id": "deepseek-ai/DeepSeek-V3.1", "name": "DeepSeek V3.1 via vLLM",
        "compat": {
            "thinkingFormat": "chat-template", "supportsReasoningEffort": false,
            "chatTemplateKwargs": {"thinking": {"$var": "thinking.enabled"}},
        },
    }));
    for (reasoning, expected) in [(Some("high"), true), (None, false)] {
        let extra = reasoning.map_or_else(|| json!({}), |level| json!({"reasoning": level}));
        let params = params(&model, hi(), extra).await;
        assert_eq!(
            params["chat_template_kwargs"],
            json!({"thinking": expected})
        );
        assert!(params.get("thinking").is_none());
        assert!(params.get("reasoning_effort").is_none());
    }
}

#[tokio::test]
async fn uses_qwen_chat_template_thinking_kwargs() {
    let model = local_model(json!({
        "id": "Qwen/Qwen3-Coder", "name": "Qwen3 Coder via vLLM",
        "compat": {"thinkingFormat": "qwen-chat-template", "supportsReasoningEffort": false},
    }));
    for (reasoning, expected) in [(Some("high"), true), (None, false)] {
        let extra = reasoning.map_or_else(|| json!({}), |level| json!({"reasoning": level}));
        let params = params(&model, hi(), extra).await;
        assert_eq!(
            params["chat_template_kwargs"],
            json!({"enable_thinking": expected, "preserve_thinking": true})
        );
        assert!(params.get("reasoning_effort").is_none());
    }
}

#[tokio::test]
async fn uses_configurable_chat_template_effort_kwargs_with_static_kwargs() {
    let model = local_model(json!({
        "id": "unsloth/gpt-oss-120b-GGUF", "name": "GPT OSS via vLLM",
        "thinkingLevelMap": {"xhigh": "max"},
        "compat": {
            "thinkingFormat": "chat-template", "supportsReasoningEffort": false,
            "chatTemplateKwargs": {
                "preserve_thinking": true,
                "reasoning_effort": {"$var": "thinking.effort", "omitWhenOff": true},
            },
        },
    }));
    let params = params(&model, hi(), json!({"reasoning": "xhigh"})).await;
    assert_eq!(
        params["chat_template_kwargs"],
        json!({"preserve_thinking": true, "reasoning_effort": "max"})
    );
    assert!(params.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn uses_ant_ling_compatibility_metadata() {
    let model = builtin("ant-ling", "Ling-3.1-flash");
    assert_subset(
        &model_value(&model)["compat"],
        &json!({
            "supportsStore": false, "supportsReasoningEffort": false, "maxTokensField": "max_tokens",
            "thinkingFormat": "deepseek", "supportsStrictMode": true, "supportsLongCacheRetention": false,
        }),
        "compat",
    );
    let context = pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "Follow instructions.",
            "messages": [{"role": "user", "content": "Hi", "timestamp": 1}],
        }))
        .expect("context"),
    );
    let params = params(
        &model,
        context,
        json!({"maxTokens": 123, "reasoning": "high", "cacheRetention": "long", "sessionId": "ant-ling-session"}),
    )
    .await;
    assert_eq!(params["max_tokens"].as_f64(), Some(123.0));
    assert!(params.get("max_completion_tokens").is_none());
    assert_eq!(params["messages"][0]["role"], "system");
    assert_eq!(params["thinking"], json!({"type": "enabled"}));
    assert!(params.get("reasoning_effort").is_none());
    assert!(params.get("store").is_none());
    assert!(params.get("prompt_cache_key").is_none());
    assert!(params.get("prompt_cache_retention").is_none());
}

#[tokio::test]
async fn sends_identical_requests_for_the_deprecated_ant_ling_format_and_deepseek() {
    let model = builtin("ant-ling", "Ling-3.1-flash");
    let mut legacy = model_value(&model);
    legacy["compat"]["thinkingFormat"] = json!("ant-ling");
    let legacy = crate::provider_support::model(legacy);
    for reasoning in [None, Some("high")] {
        let extra = reasoning.map_or_else(|| json!({}), |level| json!({"reasoning": level}));
        assert_eq!(
            params(&legacy, hi(), extra.clone()).await,
            params(&model, hi(), extra).await,
            "{reasoning:?}"
        );
    }
}

#[tokio::test]
async fn toggles_ant_ling_thinking_on_or_off_for_every_thinking_level() {
    let model = builtin("ant-ling", "Ling-3.1-flash");
    assert_eq!(levels(&model), ["off", "high"]);
    for reasoning in ["minimal", "low", "medium", "high", "xhigh"] {
        let params = params(&model, hi(), json!({"reasoning": reasoning})).await;
        assert_eq!(
            params["thinking"],
            json!({"type": "enabled"}),
            "{reasoning}"
        );
        assert!(params.get("reasoning_effort").is_none(), "{reasoning}");
    }
    let off = params(&model, hi(), json!({})).await;
    assert_eq!(off["thinking"], json!({"type": "disabled"}));
    assert!(off.get("reasoning_effort").is_none());
}
