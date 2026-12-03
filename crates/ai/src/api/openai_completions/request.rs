use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::{
    api::{
        github_copilot_headers::build_copilot_dynamic_headers,
        openai_prompt_cache::{cache_retention, clamp_openai_prompt_cache_key},
        simple_options::{effort_name, resolve_sampling_params, thinking_budget},
    },
    providers::compat_schema::ResolvedCompat,
    types::{CacheRetention, JsonObject, Model, StreamError, ThinkingLevel, TranscriptContext},
    utils::{
        http::{DEFAULT_TIMEOUT_MS, HttpRequest, apply_headers, build_sdk_url, sdk_headers},
        identity::get_identity_headers,
        transcript::resolve_transcript_tools,
    },
};

use super::{
    OpenAICompletionsOptions,
    messages::{convert_messages, convert_tools, has_tool_history},
};

pub(super) fn build_request(
    model: &Model,
    context: &TranscriptContext,
    options: &OpenAICompletionsOptions,
    compat: &ResolvedCompat<'_>,
    grammar_properties: &HashMap<String, String>,
    api_key: &str,
) -> Result<HttpRequest, StreamError> {
    let retention = cache_retention(&options.stream);
    let body = build_params(
        model,
        context,
        options,
        compat,
        retention,
        grammar_properties,
    )?;
    let base_url = if model.base_url.is_empty() {
        "https://api.openai.com/v1"
    } else {
        &model.base_url
    };
    let url = build_sdk_url(base_url, "chat/completions")?;

    let timeout = options.stream.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    let mut headers = sdk_headers(api_key, timeout);

    let mut defaults = get_identity_headers(model, &options.stream.identity);
    defaults.extend(model.headers.clone());
    if model.provider == "github-copilot" {
        defaults.extend(build_copilot_dynamic_headers(&context.messages));
    }
    if let Some(session_id) = options
        .stream
        .session_id
        .as_ref()
        .filter(|id| !id.is_empty())
        && retention != CacheRetention::None
        && compat.send_session_affinity_headers
    {
        if compat.session_affinity_format == "openrouter" {
            defaults.insert("x-session-id".into(), Some(session_id.clone()));
        } else {
            if compat.session_affinity_format == "openai" {
                defaults.insert("session_id".into(), Some(session_id.clone()));
            }
            defaults.insert("x-client-request-id".into(), Some(session_id.clone()));
            defaults.insert("x-session-affinity".into(), Some(session_id.clone()));
        }
    }
    defaults.extend(options.stream.headers.clone());

    apply_headers(&mut headers, defaults)?;
    headers.insert("content-type".into(), "application/json".into());
    Ok(HttpRequest {
        method: "POST".into(),
        url,
        headers,
        body: Value::Object(body),
        body_bytes: None,
    })
}

fn build_params(
    model: &Model,
    context: &TranscriptContext,
    options: &OpenAICompletionsOptions,
    compat: &ResolvedCompat<'_>,
    retention: CacheRetention,
    properties: &HashMap<String, String>,
) -> Result<JsonObject, StreamError> {
    let overrides = compat.overrides;
    let transcript = resolve_transcript_tools(&context.messages, compat.tool_additions().into());
    let mut messages = convert_messages(
        model,
        context,
        compat,
        properties,
        transcript.folded_system_messages,
    )?;
    let mut tools = if !transcript.request_tools.is_empty() {
        Some(convert_tools(
            transcript.request_tools.iter().map(AsRef::as_ref),
            compat,
        )?)
    } else if compat.requires_tools_with_tool_history && has_tool_history(&context.messages) {
        Some(Vec::new())
    } else {
        None
    };
    let long = retention == CacheRetention::Long && compat.supports_long_cache_retention;
    if compat.cache_control_format == Some("anthropic") && retention != CacheRetention::None {
        apply_cache_control(&mut messages, tools.as_deref_mut(), long);
    }
    let mut params = Map::from_iter([
        ("model".into(), json!(model.id)),
        ("messages".into(), json!(messages)),
        ("stream".into(), json!(true)),
    ]);
    let prompt_cache_key =
        match overrides.and_then(|compat| compat.prompt_cache_key_mode.as_deref()) {
            Some("enabled") => true,
            Some("disabled") => false,
            _ => model.base_url.contains("api.openai.com") || long,
        };
    if prompt_cache_key
        && retention != CacheRetention::None
        && let Some(session_id) = options.stream.session_id.as_deref()
    {
        params.insert(
            "prompt_cache_key".into(),
            json!(clamp_openai_prompt_cache_key(session_id)),
        );
    }
    if long {
        params.insert("prompt_cache_retention".into(), json!("24h"));
    }
    if compat.supports_usage_in_streaming {
        params.insert("stream_options".into(), json!({ "include_usage": true }));
    }
    if compat.supports_store {
        params.insert("store".into(), json!(false));
    }
    let max_tokens = options.stream.max_tokens.filter(|&tokens| tokens != 0);
    if let Some(max_tokens) = max_tokens {
        params.insert(compat.max_tokens_field.into(), json!(max_tokens));
    }
    if let Some(temperature) = options.stream.temperature {
        params.insert("temperature".into(), json!(temperature));
    }
    if let Some(tools) = tools {
        if !tools.is_empty() && compat.zai_tool_stream {
            params.insert("tool_stream".into(), json!(true));
        }
        params.insert("tools".into(), json!(tools));
    }
    if let Some(choice) = options
        .tool_choice
        .as_ref()
        .filter(|value| !value.is_null() && *value != "")
    {
        params.insert("tool_choice".into(), choice.clone());
    }
    if let Some(priority) = overrides.and_then(|compat| compat.vllm_priority) {
        let priority = javascript_number(priority);
        params.insert("priority".into(), priority);
    }
    if model.reasoning {
        let budget = options.reasoning_effort.and_then(|level| {
            thinking_budget(
                level,
                &options.thinking_budgets,
                max_tokens.unwrap_or(model.max_tokens),
            )
        });
        apply_reasoning(&mut params, model, options.reasoning_effort, budget, compat);
    }

    if let Some(routing) = overrides.and_then(|compat| compat.open_router_routing.as_ref()) {
        params.insert("provider".into(), json!(routing));
    }
    if let Some(routing) = overrides.and_then(|compat| compat.vercel_gateway_routing.as_ref()) {
        let gateway: Map<_, _> = ["only", "order"]
            .into_iter()
            .filter_map(|key| {
                routing
                    .get(key)
                    .filter(|value| !value.is_null())
                    .map(|value| (key.into(), value.clone()))
            })
            .collect();
        if !gateway.is_empty() {
            params.insert("providerOptions".into(), json!({ "gateway": gateway }));
        }
    }
    params.extend(resolve_sampling_params(
        model,
        options.reasoning_effort.unwrap_or(ThinkingLevel::Off),
        &options.stream.sampling_params,
    ));
    Ok(params)
}

fn apply_reasoning(
    params: &mut JsonObject,
    model: &Model,
    effort: Option<ThinkingLevel>,
    budget: Option<i64>,
    compat: &ResolvedCompat<'_>,
) {
    let effort = effort.filter(|effort| *effort != ThinkingLevel::Off);
    let mapped = model
        .thinking_level_map
        .get(&effort.unwrap_or(ThinkingLevel::Off));
    let default = effort.map(effort_name);
    let off_is_null = effort.is_none() && mapped == Some(&None);
    let strict = mapped.map_or(default, Option::as_deref);
    let fallback = mapped.and_then(Option::as_deref).or(default);
    let mut top_level = None;

    match compat.thinking_format {
        "zai" => {
            params.insert(
                "thinking".into(),
                if effort.is_some() {
                    json!({ "type": "enabled", "clear_thinking": false })
                } else {
                    json!({ "type": "disabled" })
                },
            );
            if effort.is_some() {
                top_level = strict;
            }
        }
        "qwen" => {
            params.insert("enable_thinking".into(), json!(effort.is_some()));
            if effort.is_some() {
                top_level = fallback;
            }
        }
        "qwen-chat-template" => {
            params.insert(
                "chat_template_kwargs".into(),
                json!({ "enable_thinking": effort.is_some(), "preserve_thinking": true }),
            );
        }
        "chat-template" | "baseten" => {
            let baseten = compat.thinking_format == "baseten";
            if let Some(template) = compat.overrides.and_then(|compat| {
                if baseten {
                    compat.chat_template_args.as_ref()
                } else {
                    compat.chat_template_kwargs.as_ref()
                }
            }) {
                let values: Map<_, _> = template
                    .iter()
                    .filter_map(|(key, value)| {
                        let value = if value.is_object() {
                            if effort.is_none() && value["omitWhenOff"] == true {
                                return None;
                            }
                            match value["$var"].as_str() {
                                Some("thinking.enabled") => json!(effort.is_some()),
                                Some("thinking.budget") => json!(budget?),
                                _ => json!(strict?),
                            }
                        } else {
                            value.clone()
                        };
                        Some((key.clone(), value))
                    })
                    .collect();
                if !values.is_empty() {
                    let field = if baseten {
                        "chat_template_args"
                    } else {
                        "chat_template_kwargs"
                    };
                    params.insert(field.into(), json!(values));
                }
            }
            if baseten {
                top_level = strict;
            }
        }
        "deepseek" => {
            if !off_is_null {
                let toggle = if effort.is_some() {
                    "enabled"
                } else {
                    "disabled"
                };
                params.insert("thinking".into(), json!({ "type": toggle }));
            }
            if effort.is_some() {
                top_level = fallback;
            }
        }
        "openrouter" => {
            if !off_is_null {
                params.insert(
                    "reasoning".into(),
                    json!({ "effort": fallback.unwrap_or("none") }),
                );
            }
        }
        "together" => {
            params.insert("reasoning".into(), json!({ "enabled": effort.is_some() }));
            if effort.is_some() {
                top_level = fallback;
            }
        }
        "string-thinking" => {
            if !off_is_null {
                params.insert("thinking".into(), json!(fallback.unwrap_or("none")));
            }
        }
        _ => top_level = fallback,
    }
    if compat.supports_reasoning_effort
        && let Some(value) = top_level
    {
        params.insert("reasoning_effort".into(), json!(value));
    }
    let budget_field = compat
        .overrides
        .and_then(|value| value.thinking_token_budget_field.as_deref())
        .or(compat
            .supports_thinking_token_budget
            .then_some("thinking_token_budget"));
    if let Some((field, budget)) = budget_field.zip(budget) {
        params.insert(field.into(), json!(budget));
    }
}

fn add_cache_control(message: &mut Value, control: &Value) -> bool {
    let Some(content) = message.get_mut("content") else {
        return false;
    };
    if let Some(text) = content.as_str().filter(|text| !text.is_empty()) {
        *content = json!([{ "type": "text", "text": text, "cache_control": control }]);
        return true;
    }
    if let Some(parts) = content.as_array_mut()
        && let Some(part) = parts.iter_mut().rev().find(|part| part["type"] == "text")
    {
        part["cache_control"] = control.clone();
        return true;
    }
    false
}

fn apply_cache_control(messages: &mut [Value], tools: Option<&mut [Value]>, long: bool) {
    let control = if long {
        json!({ "type": "ephemeral", "ttl": "1h" })
    } else {
        json!({ "type": "ephemeral" })
    };
    if let Some(message) = messages
        .iter_mut()
        .find(|message| matches!(message["role"].as_str(), Some("system" | "developer")))
    {
        add_cache_control(message, &control);
    }
    if let Some(tool) = tools.and_then(|tools| tools.last_mut()) {
        tool["cache_control"] = control.clone();
    }
    for message in messages.iter_mut().rev() {
        if matches!(
            message["role"].as_str(),
            Some("user" | "assistant" | "tool")
        ) && add_cache_control(message, &control)
        {
            break;
        }
    }
}

fn javascript_number(number: f64) -> Value {
    if number.fract() == 0.0
        && number.is_finite()
        && let Some(integer) = shortest_integer(number)
    {
        return if let Ok(value) = i64::try_from(integer) {
            json!(value)
        } else if let Ok(value) = u64::try_from(integer) {
            json!(value)
        } else {
            json!(number)
        };
    }
    json!(number)
}

fn shortest_integer(number: f64) -> Option<i128> {
    let text = format!("{:e}", number.abs());
    let (mantissa, exponent) = text.split_once('e')?;
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let exponent: u32 = exponent.parse().ok()?;
    let zeros = exponent.checked_sub(u32::try_from(digits.len() - 1).ok()?)?;
    let magnitude = digits
        .parse::<i128>()
        .ok()?
        .checked_mul(10_i128.checked_pow(zeros)?)?;
    Some(if number.is_sign_negative() {
        -magnitude
    } else {
        magnitude
    })
}
