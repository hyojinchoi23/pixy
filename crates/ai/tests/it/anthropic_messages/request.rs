use super::*;
use pixy_ai::types::{CacheRetention, SimpleStreamOptions, ThinkingLevel};

async fn payloads(
    model: &Model,
    context: TranscriptContext,
    options: AnthropicOptions,
) -> Vec<HttpRequest> {
    let fetch = Arc::new(RecordingFetch::default());
    let mut options = options;
    options
        .stream
        .api_key
        .get_or_insert_with(|| "test-key".into());
    options.stream.fetch = Some(fetch.clone());
    let (_, result) = run(model, context, options).await;
    assert_eq!(wire(&result)["stopReason"], "stop", "{:?}", wire(&result));
    fetch.requests()
}

pub(super) fn system(text: &str, added: Vec<Arc<Tool>>, removed: &[&str]) -> Message {
    message(json!({"role":"system","content":text,"toolsAdded":added,
        "toolsRemoved":removed.iter().map(|name| json!({"name":name})).collect::<Vec<_>>()}))
}

fn assistant(model: &Model, content: Value, effort: Option<&str>) -> Message {
    let mut entry = json!({"role":"assistant","model":model.id,"provider":model.provider,"api":model.api,
        "content":content,"usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,
            "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},
        "stopReason":"stop"});
    if let Some(effort) = effort {
        entry["providerThinkingLevel"] = json!(effort);
    }
    message(entry)
}

#[tokio::test]
async fn forwards_simple_fetch_and_requires_explicit_auth() {
    let model = Arc::new(model(Value::Null));
    let missing =
        anthropic_messages::stream_simple(model.clone(), context(), SimpleStreamOptions::default());
    assert!(matches!(missing, Err(error) if error.message == "No API key for provider: anthropic"));

    let (fetch, options) = harness();
    let stream = anthropic_messages::stream_simple(
        model,
        context(),
        SimpleStreamOptions {
            stream: options.stream,
            ..Default::default()
        },
    )
    .expect("simple stream");
    let response = stream.result().await.expect("result");
    assert_eq!(wire(&response)["stopReason"], "stop");
    assert_eq!(fetch.requests().len(), 1);
}

#[tokio::test]
async fn shapes_budget_adaptive_and_disabled_thinking() {
    for (compat, off_supported, level, expected, effort) in [
        (
            json!(null),
            true,
            Some(ThinkingLevel::Low),
            json!({"type":"enabled","budget_tokens":2048,"display":"summarized"}),
            None,
        ),
        (
            json!({"forceAdaptiveThinking":false}),
            true,
            Some(ThinkingLevel::Low),
            json!({"type":"enabled","budget_tokens":2048,"display":"summarized"}),
            None,
        ),
        (
            json!({"forceAdaptiveThinking":true}),
            true,
            Some(ThinkingLevel::Low),
            json!({"type":"adaptive","display":"summarized"}),
            Some("low"),
        ),
        (
            json!({"forceAdaptiveThinking":true}),
            true,
            Some(ThinkingLevel::Xhigh),
            json!({"type":"adaptive","display":"summarized"}),
            Some("xhigh"),
        ),
        (
            json!({"forceAdaptiveThinking":true}),
            true,
            None,
            json!({"type":"disabled"}),
            None,
        ),
        (json!(null), true, None, json!({"type":"disabled"}), None),
        (
            json!({"forceAdaptiveThinking":true}),
            false,
            None,
            json!(null),
            None,
        ),
    ] {
        let (fetch, options) = harness();
        let mut model = model(compat);
        model.reasoning = true;
        model
            .thinking_level_map
            .insert(ThinkingLevel::Xhigh, Some("xhigh".into()));
        if !off_supported {
            model.thinking_level_map.insert(ThinkingLevel::Off, None);
        }
        let stream = anthropic_messages::stream_simple(
            Arc::new(model),
            context(),
            SimpleStreamOptions {
                stream: options.stream,
                reasoning: level,
                ..Default::default()
            },
        )
        .expect("simple stream");
        assert_eq!(
            wire(&stream.result().await.expect("result"))["stopReason"],
            "stop"
        );
        let request = &fetch.requests()[0];
        assert_eq!(request.body["thinking"], expected);
        assert_eq!(request.body["output_config"]["effort"].as_str(), effort);
        assert_eq!(
            request
                .headers
                .get("anthropic-beta")
                .is_some_and(|beta| beta.contains("interleaved-thinking")),
            expected["type"] == "enabled"
        );
    }
}

#[tokio::test]
async fn gates_temperature_and_ignores_generic_sampling_parameters() {
    for (compat, enabled, expected) in [
        (json!(null), None, Some(0.7)),
        (json!(null), Some(true), None),
        (json!({"supportsTemperature":false}), None, None),
        (json!({"supportsMidConvoEffort":true}), Some(false), None),
    ] {
        let mut options = AnthropicOptions {
            thinking_enabled: enabled,
            ..Default::default()
        };
        options.stream.temperature = Some(0.7);
        options
            .stream
            .sampling_params
            .insert("top_p".into(), json!(0.2));
        let mut model = model(compat);
        model.sampling_params.insert("top_k".into(), json!(100));
        let body = &payloads(&model, context(), options).await[0].body;
        assert_eq!(body["temperature"].as_f64(), expected);
        assert!(body.get("top_p").is_none());
        assert!(body.get("top_k").is_none());
    }
}

#[tokio::test]
async fn handles_eager_tool_streaming_and_legacy_beta() {
    for (compat, tools, eager, beta) in [
        (json!(null), vec![regular_tool("lookup")], Some(true), false),
        (
            json!({"supportsEagerToolInputStreaming":false}),
            vec![regular_tool("lookup")],
            None,
            true,
        ),
        (
            json!({"supportsEagerToolInputStreaming":false}),
            vec![],
            None,
            false,
        ),
    ] {
        let request = &payloads(
            &model(compat),
            context_with(vec![user("hi")], tools),
            AnthropicOptions::default(),
        )
        .await[0];
        assert_eq!(
            request.body["tools"][0]["eager_input_streaming"].as_bool(),
            eager
        );
        assert_eq!(
            request
                .headers
                .get("anthropic-beta")
                .is_some_and(|beta| beta.contains("fine-grained-tool-streaming")),
            beta
        );
    }
}

#[tokio::test]
async fn applies_cache_control_to_system_user_and_last_tool() {
    for (retention, env_long, compat, cache, tool_cache) in [
        (None, false, json!(null), json!({"type":"ephemeral"}), true),
        (
            None,
            true,
            json!(null),
            json!({"type":"ephemeral","ttl":"1h"}),
            true,
        ),
        (
            Some(CacheRetention::Long),
            false,
            json!(null),
            json!({"type":"ephemeral","ttl":"1h"}),
            true,
        ),
        (
            Some(CacheRetention::Long),
            false,
            json!({"supportsLongCacheRetention":false}),
            json!({"type":"ephemeral"}),
            true,
        ),
        (
            Some(CacheRetention::None),
            true,
            json!(null),
            Value::Null,
            false,
        ),
        (
            Some(CacheRetention::Long),
            false,
            json!({"supportsCacheControlOnTools":false}),
            json!({"type":"ephemeral","ttl":"1h"}),
            false,
        ),
    ] {
        let mut options = AnthropicOptions::default();
        options.stream.cache_retention = retention;
        if env_long {
            options
                .stream
                .env
                .insert(pixy_identity::ENV_CACHE_RETENTION.into(), "long".into());
        }
        let body = &payloads(
            &model(compat),
            context_with(
                vec![user("hello")],
                vec![regular_tool("first"), regular_tool("last")],
            ),
            options,
        )
        .await[0]
            .body;
        assert_eq!(body["system"][0]["cache_control"], cache);
        assert_eq!(body["messages"][0]["content"][0]["cache_control"], cache);
        assert_eq!(body["tools"][0]["cache_control"], Value::Null);
        assert_eq!(
            body["tools"][1]["cache_control"],
            if tool_cache {
                cache.clone()
            } else {
                Value::Null
            }
        );
        if cache.is_null() {
            assert_eq!(body["messages"][0]["content"], "hello");
        } else {
            assert_eq!(body["messages"][0]["content"][0]["text"], "hello");
        }
    }
}

#[tokio::test]
async fn applies_the_empty_signature_compatibility_flag() {
    for (allow, thought, signature, expected) in [
        (
            false,
            "internal reasoning",
            "",
            json!({"type":"text","text":"internal reasoning"}),
        ),
        (
            false,
            "",
            "signed-thinking",
            json!({"type":"thinking","thinking":"","signature":"signed-thinking"}),
        ),
        (
            true,
            "internal reasoning",
            " ",
            json!({"type":"thinking","thinking":"internal reasoning","signature":""}),
        ),
    ] {
        let model = model(json!({"allowEmptySignature":allow}));
        let history = assistant(
            &model,
            json!([{"type":"thinking","thinking":thought,"thinkingSignature":signature}]),
            None,
        );
        let transcript = context_with(vec![user("first"), history, user("second")], vec![]);
        let body = &payloads(&model, transcript, AnthropicOptions::default()).await[0].body;
        assert_eq!(body["messages"][1]["content"], json!([expected]));
    }
}

#[tokio::test]
async fn sends_only_strict_schemas_in_full() {
    let model = model(json!({"supportsStrictTools":true}));
    let schema = json!({"type":"object","properties":{"value":{"type":"string"},"optional":{"type":"number"}},
        "required":["value"],"title":"Full strict schema"});
    let transcript = context_with(
        vec![user("hello")],
        vec![
            tool("strict", schema.clone(), Some("require")),
            tool("legacy", schema, None),
        ],
    );
    let body = &payloads(&model, transcript, AnthropicOptions::default()).await[0].body;
    let strict = &body["tools"][0];
    assert_eq!(strict["strict"], true);
    assert_eq!(strict["input_schema"]["additionalProperties"], false);
    assert_eq!(
        strict["input_schema"]["required"],
        json!(["value", "optional"])
    );
    assert_eq!(
        strict["input_schema"]["properties"]["optional"]["anyOf"],
        json!([{"type":"number"},{"type":"null"}])
    );
    assert_eq!(strict["input_schema"]["title"], "Full strict schema");
    assert!(body["tools"][1].get("strict").is_none());
    assert!(body["tools"][1]["input_schema"].get("title").is_none());
}

#[tokio::test]
async fn preserves_schema_declarations_and_downgrades_unsupported_preferred_schemas() {
    let model = model(json!({"supportsStrictTools":true}));
    let transcript = context_with(
        vec![user("hello")],
        vec![
            tool(
                "refs",
                json!({"type":"object","properties":{"value":{"$ref":"#/$defs/word"}},
            "$defs":{"word":{"type":"string"}},"definitions":{"legacy":{"type":"string"}}}),
                None,
            ),
            tool(
                "draft7",
                json!({"type":"object","$schema":"http://json-schema.org/draft-07/schema#",
            "properties":{"tuple":{"type":"array","items":[{"type":"string"},{"type":"boolean"}]}}}),
                None,
            ),
            tool(
                "bounded",
                json!({"type":"object","properties":{"n":{"type":"number","minimum":1}}}),
                Some("prefer"),
            ),
        ],
    );
    let body = &payloads(&model, transcript, AnthropicOptions::default()).await[0].body;
    assert_eq!(
        body["tools"][0]["input_schema"]["$defs"]["word"],
        json!({"type":"string"})
    );
    assert_eq!(
        body["tools"][0]["input_schema"]["definitions"]["legacy"],
        json!({"type":"string"})
    );
    assert_eq!(
        body["tools"][0]["input_schema"]["properties"]["value"]["$ref"],
        "#/$defs/word"
    );
    assert_eq!(
        body["tools"][1]["input_schema"]["$schema"],
        "http://json-schema.org/draft-07/schema#"
    );
    assert_eq!(
        body["tools"][1]["input_schema"]["properties"]["tuple"]["items"],
        json!([{"type":"string"},{"type":"boolean"}])
    );
    assert!(body["tools"][2].get("strict").is_none());
    assert_eq!(
        body["tools"][2]["input_schema"]["properties"]["n"]["minimum"],
        1
    );
}

#[tokio::test]
async fn keeps_error_images_after_consecutive_tool_results() {
    let model = model(Value::Null);
    let calls = assistant(
        &model,
        json!([
            {"type":"toolCall","id":"tool_1","name":"read","arguments":{}},
            {"type":"toolCall","id":"tool_2","name":"read","arguments":{}},
        ]),
        None,
    );
    let result = |id: &str, content| {
        message(
            json!({"role":"toolResult","toolCallId":id,"toolName":"read","content":content,"isError":true}),
        )
    };
    let transcript = context_with(
        vec![
            user("read"),
            calls,
            result(
                "tool_1",
                json!([{"type":"text","text":"error"},{"type":"image","mimeType":"image/png","data":"image"},{"type":"image","mimeType":"image/png","data":"image2"}]),
            ),
            result("tool_2", json!([{"type":"text","text":"plain error"}])),
        ],
        vec![],
    );
    let body = &payloads(&model, transcript, AnthropicOptions::default()).await[0].body;
    assert_eq!(
        body["messages"][2]["content"],
        json!([
            {"type":"tool_result","tool_use_id":"tool_1","is_error":true,"content":"error\n(image attached after the tool results)"},
            {"type":"tool_result","tool_use_id":"tool_2","is_error":true,"content":"plain error"},
            {"type":"text","text":"Images from the error result of tool call tool_1 (read):"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"image"}},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"image2"},"cache_control":{"type":"ephemeral"}},
        ])
    );
}

#[tokio::test]
async fn sends_native_tool_removals_and_redefinitions() {
    let compat = json!({"supportsMidConvoSystemMessages":true,"supportsMidConvoToolChanges":true});
    let model = model(compat);
    let initial = system(
        "base prompt",
        vec![regular_tool("base"), regular_tool("removed")],
        &[],
    );
    let mut redefined = (*regular_tool("base")).clone();
    redefined.description = "changed".into();
    let transcript = TranscriptContext {
        messages: vec![
            initial,
            user("before"),
            system(
                "updated guidance",
                vec![Arc::new(redefined), regular_tool("late")],
                &["base", "removed"],
            ),
        ],
    };
    let request = &payloads(&model, transcript, AnthropicOptions::default()).await[0];
    assert!(request.headers["anthropic-beta"].contains("inline-tools-"));
    let body = &request.body;
    assert_eq!(body["tools"][0]["description"], "Tool base");
    assert_eq!(body["tools"][1]["cache_control"]["type"], "ephemeral");
    assert_eq!(
        body["tools"][2]["name"],
        pixy_identity::PROVIDER_DEFERRED_TOOL_PLACEHOLDER
    );
    let update = &body["messages"][1]["content"];
    assert_eq!(update[0]["text"], "updated guidance");
    assert_eq!(
        update[1],
        json!({"type":"tool_removal","tool":{"type":"tool_reference","name":"removed"}})
    );
    assert_eq!(update[2]["tool"]["definition"]["description"], "changed");
    assert_eq!(update[3]["tool"]["definition"]["name"], "late");
    assert!(
        update[3]["tool"]["definition"]
            .get("cache_control")
            .is_none()
    );
    assert_eq!(update[3]["cache_control"]["type"], "ephemeral");
}

#[tokio::test]
async fn folds_tool_updates_without_both_capabilities_and_requires_initial_tools() {
    for (mid_system, mid_tools, initial_tools) in [
        (false, false, true),
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let model = model(
            json!({"supportsMidConvoSystemMessages":mid_system,"supportsMidConvoToolChanges":mid_tools}),
        );
        let initial = if initial_tools {
            vec![regular_tool("base")]
        } else {
            vec![]
        };
        let transcript = TranscriptContext {
            messages: vec![
                system("base prompt", initial, &[]),
                user("before"),
                system("updated guidance", vec![regular_tool("late")], &["base"]),
            ],
        };
        let request = &payloads(&model, transcript, AnthropicOptions::default()).await[0];
        assert!(
            request
                .headers
                .get("anthropic-beta")
                .is_none_or(|value| !value.contains("inline-tools"))
        );
        let body = &request.body;
        assert_eq!(body["tools"].as_array().expect("tools").len(), 1);
        assert_eq!(body["tools"][0]["name"], "late");
        if mid_system {
            assert_eq!(
                body["messages"][1]["content"],
                json!([{"type":"text","text":"updated guidance","cache_control":{"type":"ephemeral"}}])
            );
        } else {
            assert_eq!(body["system"][0]["text"], "base prompt\n\nupdated guidance");
            assert_eq!(body["messages"].as_array().expect("messages").len(), 1);
        }
    }
}

#[tokio::test]
async fn delays_updates_past_empty_assistant_messages() {
    let model = model(json!({"supportsMidConvoSystemMessages":true}));
    let mut messages = vec![
        user("hi"),
        system("update", vec![], &[]),
        assistant(&model, json!([{"type":"text","text":" "}]), None),
        user("again"),
    ];
    for roles in [
        vec!["user", "user", "system"],
        vec!["user", "user", "system", "assistant", "user"],
    ] {
        let body = &payloads(
            &model,
            context_with(messages.clone(), vec![]),
            AnthropicOptions::default(),
        )
        .await[0]
            .body;
        let got: Vec<_> = body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|message| message["role"].as_str().expect("role"))
            .collect();
        assert_eq!(got, roles);
        messages.extend([
            assistant(&model, json!([{"type":"text","text":"answer"}]), None),
            user("third"),
        ]);
    }
}

#[tokio::test]
async fn preserves_historical_effort_and_appends_the_current_marker() {
    let mut model = model(json!({"forceAdaptiveThinking":true,"supportsMidConvoEffort":true}));
    model.reasoning = true;
    let mut other = model.clone();
    other.provider = "another".into();
    let blocks = json!([{"type":"text","text":"answer"}]);
    let transcript = context_with(
        vec![
            user("first"),
            assistant(&model, blocks.clone(), None),
            assistant(&other, blocks.clone(), Some("max")),
            user("next"),
            assistant(&model, blocks, Some("medium")),
            user("last"),
        ],
        vec![],
    );
    for effort in [
        None,
        Some("low"),
        Some("medium"),
        Some("high"),
        Some("xhigh"),
        Some("max"),
    ] {
        let (fetch, mut options) = harness();
        options.thinking_enabled = Some(true);
        options.effort = effort.map(str::to_owned);
        let (_, reply) = run(&model, transcript.clone(), options).await;
        let active = effort.unwrap_or("high");
        let request = &fetch.requests()[0];
        let markers: Vec<_> = request.body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .enumerate()
            .filter_map(|(index, message)| {
                message["output_config"]["effort"]
                    .as_str()
                    .map(|effort| (index, effort))
            })
            .collect();
        assert_eq!(markers, [(4, "medium"), (7, active)]);
        assert_eq!(
            request.body["thinking"]["block_binding"]["prefix_mismatch_behavior"],
            "drop_block"
        );
        assert_eq!(request.body["output_config"]["effort"], "low");
        assert!(request.headers["anthropic-beta"].contains("mid-conversation-output-config-"));
        assert!(request.headers["anthropic-beta"].contains("thinking-binding-controls-"));
        assert_eq!(wire(&reply)["providerThinkingLevel"], active);
    }
}

#[tokio::test]
async fn disables_managed_thinking_only_when_the_model_supports_off() {
    for (mid_effort, off_supported, enable, thinking, effort) in [
        (true, true, false, "disabled", None),
        (true, false, false, "adaptive", Some("low")),
        (false, true, true, "adaptive", Some("high")),
    ] {
        let mut model =
            model(json!({"forceAdaptiveThinking":true,"supportsMidConvoEffort":mid_effort}));
        model.reasoning = true;
        if !off_supported {
            model.thinking_level_map.insert(ThinkingLevel::Off, None);
        }
        let options = AnthropicOptions {
            thinking_enabled: Some(enable),
            effort: Some("high".into()),
            ..Default::default()
        };
        let body = &payloads(&model, context(), options).await[0].body;
        assert_eq!(body["thinking"]["type"], thinking);
        assert_eq!(body["output_config"]["effort"].as_str(), effort);
        assert_eq!(
            body["messages"].as_array().expect("messages").len(),
            if mid_effort && !off_supported { 2 } else { 1 }
        );
    }
}
