use indexmap::IndexSet;
use pixy_identity::PROVIDER_DEFERRED_TOOL_PLACEHOLDER;
use serde_json::{Value, json};

use crate::{
    api::constrained_sampling::strict_tool_parameters_with,
    providers::{
        compat_schema::AnthropicFallbackModel,
        registration::{builtin_provider, default_anthropic_message_threads},
    },
    types::{
        CacheRetention, ConstrainedSampling, ConstrainedSamplingConfig, Message, Model,
        ProviderHeaders, StreamError, StrictSampling, ThinkingLevel, Tool, TranscriptContext,
    },
    utils::{
        http::{HttpHeaders, HttpRequest, apply_headers, build_sdk_url},
        identity::get_identity_headers,
        openrouter_cost::is_openrouter_model,
        text::get_system_message_text,
        transcript::get_current_tools,
    },
};

use super::{
    AnthropicOptions,
    messages::{Conversion, claude_code_name},
};

pub(super) const INTERLEAVED: &str = "interleaved-thinking-2025-05-14";
pub(super) const EFFORT: &str = "mid-conversation-output-config-2026-07-01";
pub(super) const BINDING: &str = "thinking-binding-controls-2026-08-01";
pub(super) const THREADS: &str = "message-threads-2026-08-12";

pub(super) struct Compat<'a> {
    pub eager_tools: bool,
    pub long_cache: bool,
    pub cache_on_tools: bool,
    pub affinity: Option<&'a str>,
    pub temperature: bool,
    pub empty_signature: bool,
    pub strict_tools: bool,
    pub mid_system: bool,
    pub mid_tools: bool,
    pub adaptive: bool,
    pub mid_effort: bool,
    pub threads: bool,
    pub fallbacks: &'a [AnthropicFallbackModel],
}

impl<'a> Compat<'a> {
    pub fn new(model: &'a Model) -> Self {
        let compat = model.compat.as_ref();
        let openrouter = is_openrouter_model(model);
        Self {
            eager_tools: compat
                .and_then(|c| c.supports_eager_tool_input_streaming)
                .unwrap_or(true),
            long_cache: compat
                .and_then(|c| c.supports_long_cache_retention)
                .unwrap_or(true),
            cache_on_tools: compat
                .and_then(|c| c.supports_cache_control_on_tools)
                .unwrap_or(true),
            affinity: compat
                .and_then(|c| c.send_session_affinity_headers)
                .unwrap_or(openrouter)
                .then(|| {
                    compat
                        .and_then(|c| c.session_affinity_format.as_deref())
                        .unwrap_or(if openrouter {
                            "openrouter"
                        } else {
                            "anthropic"
                        })
                }),
            temperature: compat.and_then(|c| c.supports_temperature).unwrap_or(true),
            empty_signature: compat
                .and_then(|c| c.allow_empty_signature)
                .unwrap_or(false),
            strict_tools: compat
                .and_then(|c| c.supports_strict_tools)
                .unwrap_or(false),
            mid_system: compat
                .and_then(|c| c.supports_mid_convo_system_messages)
                .unwrap_or(false),
            mid_tools: compat
                .and_then(|c| c.supports_mid_convo_tool_changes)
                .unwrap_or(false),
            adaptive: compat
                .and_then(|c| c.force_adaptive_thinking)
                .unwrap_or(false),
            mid_effort: compat
                .and_then(|c| c.supports_mid_convo_effort)
                .unwrap_or(false),
            threads: compat
                .and_then(|c| c.supports_message_threads)
                .unwrap_or_else(|| default_anthropic_message_threads(&model.base_url)),
            fallbacks: compat.map_or(&[], |c| &c.allowed_fallback_models),
        }
    }
}

pub(super) struct BuiltParams {
    pub body: Value,
    pub preferred_strict: bool,
    pub effort: Option<String>,
}

pub(super) fn build_params(
    model: &Model,
    context: &TranscriptContext,
    options: &AnthropicOptions,
    compat: &Compat<'_>,
    oauth: bool,
    threads: bool,
    downgrade: bool,
) -> Result<BuiltParams, StreamError> {
    let base = &options.stream;
    let cache = match super::retention(options) {
        CacheRetention::None => None,
        CacheRetention::Long if compat.long_cache => Some(json!({"type":"ephemeral","ttl":"1h"})),
        _ => Some(json!({"type":"ephemeral"})),
    };
    let initial = match context.messages.first() {
        Some(Message::System(system)) => Some(system),
        _ => None,
    };
    let native_tools = compat.mid_system
        && compat.mid_tools
        && initial.is_some_and(|message| !message.tools_added.is_empty());
    let current_tools = get_current_tools(&context.messages);
    let disabled = model.reasoning
        && options.thinking_enabled == Some(false)
        && model.thinking_level_map.get(&ThinkingLevel::Off) != Some(&None);
    let managed_effort =
        (compat.mid_effort && !disabled).then(|| options.effort.as_deref().unwrap_or("high"));
    let mut conversion = Conversion {
        oauth,
        compat,
        downgrade,
        managed_provider: managed_effort.map(|_| model.provider.as_str()),
        native_tools,
        preferred_strict: false,
    };
    let mut messages = conversion.messages(
        model,
        &context.messages[usize::from(initial.is_some())..],
        cache.as_ref(),
    )?;
    if let Some(effort) = managed_effort {
        messages.push(super::messages::effort_message(effort));
    }

    let mut body = json!({
        "model": model.id, "messages": messages, "max_tokens": base.max_tokens.unwrap_or(model.max_tokens), "stream": true,
    });
    let beta = beta_features(
        model,
        options,
        compat,
        oauth,
        native_tools,
        threads,
        !current_tools.is_empty(),
    );
    if !beta.is_empty() {
        body["betas"] = json!(beta);
    }

    let mut system = Vec::new();
    if oauth {
        system.push(text_with_cache(
            "You are Claude Code, Anthropic's official CLI for Claude.",
            cache.as_ref(),
        ));
    }
    if let Some(text) = initial
        .map(|message| get_system_message_text(message))
        .filter(|text| !text.is_empty())
    {
        system.push(text_with_cache(&text, cache.as_ref()));
    }
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if let Some(temperature) = base.temperature
        && options.thinking_enabled != Some(true)
        && !compat.mid_effort
        && compat.temperature
    {
        body["temperature"] = json!(temperature);
    }

    let tool_cache = cache.as_ref().filter(|_| compat.cache_on_tools);
    if let Some(initial) = initial.filter(|_| native_tools) {
        let mut tools = conversion.tools(&initial.tools_added, tool_cache)?;
        tools.push(json!({
            "name": PROVIDER_DEFERRED_TOOL_PLACEHOLDER,
            "description":"Reserved placeholder. Never available. Never call this.",
            "input_schema":{"type":"object","properties":{},"required":[]},
            "defer_loading":true,
        }));
        body["tools"] = json!(tools);
    } else if !current_tools.is_empty() {
        body["tools"] = json!(conversion.tools(&current_tools, tool_cache)?);
    }

    let display = options.thinking_display.as_deref().unwrap_or("summarized");
    if disabled {
        body["thinking"] = json!({"type":"disabled"});
    } else if managed_effort.is_some() {
        body["thinking"] = json!({"type":"adaptive","display":display,"block_binding":{"prefix_mismatch_behavior":"drop_block"}});
        body["output_config"] = json!({"effort":"low"});
    } else if model.reasoning && options.thinking_enabled == Some(true) {
        if compat.adaptive {
            body["thinking"] = json!({"type":"adaptive","display":display});
            if let Some(effort) = &options.effort {
                body["output_config"] = json!({"effort":effort});
            }
        } else {
            let budget = options
                .thinking_budget_tokens
                .filter(|&budget| budget != 0)
                .unwrap_or(1024);
            body["thinking"] = json!({"type":"enabled","display":display,"budget_tokens":budget});
        }
    }

    if let Some(user_id) = base.metadata.get("user_id").and_then(Value::as_str) {
        body["metadata"] = json!({"user_id":user_id});
    }
    if let Some(choice) = &options.tool_choice {
        body["tool_choice"] = choice
            .as_str()
            .map_or_else(|| choice.clone(), |choice| json!({"type":choice}));
    }
    if !compat.fallbacks.is_empty() {
        body["fallbacks"] = json!(
            compat
                .fallbacks
                .iter()
                .map(|fallback| json!({"model":fallback.model}))
                .collect::<Vec<_>>()
        );
    }
    Ok(BuiltParams {
        body,
        preferred_strict: conversion.preferred_strict,
        effort: managed_effort.map(str::to_owned),
    })
}

fn beta_features<'a>(
    model: &'a Model,
    options: &'a AnthropicOptions,
    compat: &Compat<'_>,
    oauth: bool,
    native_tools: bool,
    threads: bool,
    has_tools: bool,
) -> IndexSet<&'a str> {
    if let Some(configured) = model
        .headers
        .iter()
        .chain(&options.stream.headers)
        .rfind(|(name, _)| name.eq_ignore_ascii_case("anthropic-beta"))
        .map(|(_, value)| value)
    {
        return configured
            .iter()
            .flat_map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|feature| !feature.is_empty())
            })
            .collect();
    }
    let mut flags = IndexSet::new();
    if oauth {
        flags.extend(["claude-code-20250219", "oauth-2025-04-20"]);
    }
    if has_tools && !compat.eager_tools {
        flags.insert("fine-grained-tool-streaming-2025-05-14");
    }
    if model.reasoning
        && options.thinking_enabled == Some(true)
        && options.interleaved_thinking.unwrap_or(true)
        && !compat.adaptive
    {
        flags.insert(INTERLEAVED);
    }
    if !compat.fallbacks.is_empty() {
        flags.insert("server-side-fallback-2026-07-01");
    }
    if compat.mid_effort {
        flags.extend([EFFORT, BINDING]);
    }
    if native_tools {
        flags.insert("inline-tools-2026-09-15");
    }
    if threads {
        flags.insert(THREADS);
    }
    flags
}

pub(super) fn text_with_cache(text: &str, cache: Option<&Value>) -> Value {
    let mut block = json!({"type":"text","text":text});
    if let Some(cache) = cache {
        block["cache_control"] = cache.clone();
    }
    block
}

pub(super) fn preferred(tool: &Tool) -> bool {
    matches!(
        tool.constrained_sampling,
        Some(ConstrainedSampling::Config(
            ConstrainedSamplingConfig::JsonSchema {
                strict: StrictSampling::Prefer
            }
        ))
    )
}

pub(super) fn convert_tool(
    tool: &Tool,
    oauth: bool,
    compat: &Compat<'_>,
    downgrade: bool,
) -> Result<(Value, bool), StreamError> {
    let preferred = preferred(tool);
    let strict = if downgrade && preferred {
        None
    } else {
        strict_tool_parameters_with(tool, compat.strict_tools, unsupported_keyword)?
    };
    let schema = strict.as_ref().unwrap_or(&tool.parameters);
    let mut input = strict.clone().unwrap_or_else(|| json!({}));
    input["type"] = json!("object");
    input["properties"] = schema
        .get("properties")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    input["required"] = schema
        .get("required")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!([]));
    for key in ["additionalProperties", "$schema", "$defs", "definitions"] {
        if let Some(value) = schema.get(key) {
            input[key] = value.clone();
        }
    }
    let mut definition = json!({
        "name": if oauth { claude_code_name(&tool.name) } else { &tool.name },
        "description":tool.description,"input_schema":input,
    });
    if compat.eager_tools {
        definition["eager_input_streaming"] = json!(true);
    }
    if strict.is_some() {
        definition["strict"] = json!(true);
    }
    Ok((definition, preferred && strict.is_some()))
}

fn unsupported_keyword(key: &str, value: &Value) -> bool {
    match key {
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf"
        | "maxItems" | "uniqueItems" | "minContains" | "maxContains" | "minProperties"
        | "maxProperties" => true,
        "minItems" => !matches!(value.as_f64(), Some(0.0 | 1.0)),
        "format" => !matches!(
            value.as_str(),
            Some(
                "date-time"
                    | "time"
                    | "date"
                    | "duration"
                    | "email"
                    | "hostname"
                    | "uri"
                    | "ipv4"
                    | "ipv6"
                    | "uuid"
            )
        ),
        _ => false,
    }
}

pub(super) struct RequestTemplate {
    pub url: String,
    pub headers: HttpHeaders,
}

impl RequestTemplate {
    pub fn new(
        model: &Model,
        context: &TranscriptContext,
        options: &AnthropicOptions,
        compat: &Compat<'_>,
        auth: &super::auth::RequestAuth,
        session: Option<&str>,
    ) -> Result<Self, StreamError> {
        let mut headers = HttpHeaders::from([
            ("accept".into(), "application/json".into()),
            ("anthropic-version".into(), "2023-06-01".into()),
            (
                "anthropic-dangerous-direct-browser-access".into(),
                "true".into(),
            ),
            ("content-type".into(), "application/json".into()),
            ("x-stainless-retry-count".into(), "0".into()),
        ]);
        let timeout = options
            .stream
            .timeout_ms
            .unwrap_or(crate::utils::http::DEFAULT_TIMEOUT_MS);
        headers.insert("x-stainless-timeout".into(), (timeout / 1000).to_string());
        auth.apply(&mut headers);
        if auth.oauth() {
            headers.insert("user-agent".into(), "claude-cli/2.1.322".into());
            headers.insert("x-app".into(), "cli".into());
        } else {
            apply_headers(
                &mut headers,
                get_identity_headers(model, &options.stream.identity),
            )?;
        }
        let provider = builtin_provider(&model.provider);
        if provider.is_none_or(|entry| entry.anthropic_session_affinity)
            && !auth.oauth()
            && let Some((format, session)) = compat.affinity.zip(session)
        {
            let header = if format == "openrouter" {
                "x-session-id"
            } else {
                "x-session-affinity"
            };
            headers.insert(header.into(), session.into());
        }
        apply_headers(&mut headers, model.headers.clone())?;
        if let Some(hook) = provider.and_then(|entry| entry.dynamic_request_headers) {
            apply_headers(&mut headers, hook(&context.messages))?;
        }
        apply_headers(&mut headers, options.stream.headers.clone())?;
        headers.insert("content-type".into(), "application/json".into());

        if !headers
            .get("authorization")
            .is_some_and(|value| !value.is_empty())
            && !headers
                .get("x-api-key")
                .is_some_and(|value| !value.is_empty())
            && !header_removed("authorization", &model.headers, &options.stream.headers)
            && !header_removed("x-api-key", &model.headers, &options.stream.headers)
        {
            return Err(StreamError::new(
                "Could not resolve authentication method. Expected one of apiKey, authToken, credentials, config, or profile to be set. Or for one of the \"X-Api-Key\" or \"Authorization\" headers to be explicitly omitted",
            ));
        }
        Ok(Self {
            url: build_sdk_url(&model.base_url, "v1/messages?beta=true")?,
            headers,
        })
    }

    pub fn request(&self, mut body: Value, federated: bool) -> HttpRequest {
        let mut headers = self.headers.clone();
        let beta = body
            .as_object_mut()
            .and_then(|object| object.shift_remove("betas"));
        if let Some(values) = beta.as_ref().and_then(Value::as_array) {
            let values: Vec<_> = values.iter().filter_map(Value::as_str).collect();
            headers.insert("anthropic-beta".into(), values.join(","));
        }
        for (field, header) in [
            ("user_profile_id", "anthropic-user-profile-id"),
            ("workspace_id", "anthropic-workspace-id"),
        ] {
            if let Some(value) = body
                .as_object_mut()
                .and_then(|object| object.shift_remove(field))
                && let Some(value) = value.as_str()
            {
                headers.insert(header.into(), value.into());
            }
        }
        if federated {
            let mut betas: Vec<_> = headers
                .get("anthropic-beta")
                .into_iter()
                .flat_map(|value| value.split(',').map(str::trim))
                .collect();
            if !betas.contains(&"oauth-2025-04-20") {
                betas.push("oauth-2025-04-20");
                headers.insert("anthropic-beta".into(), betas.join(","));
            }
        }
        HttpRequest {
            method: "POST".into(),
            url: self.url.clone(),
            headers,
            body,
            body_bytes: None,
        }
    }
}

fn header_removed(name: &str, model: &ProviderHeaders, options: &ProviderHeaders) -> bool {
    model
        .iter()
        .chain(options)
        .rfind(|(key, _)| key.eq_ignore_ascii_case(name))
        .is_some_and(|(_, value)| value.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::ported_tests::{context, model},
        utils::transcript::resolve_transcript,
    };

    #[test]
    fn host_context_revisions_stay_in_messages_when_inline_system_is_unavailable() {
        let model = model(json!({"api": "anthropic-messages", "provider": "anthropic"}));
        let compat = Compat::new(&model);
        assert!(!compat.mid_system);
        let initial = context(json!({
            "systemPrompt": "Static preamble",
            "messages": [
                {"role": "user", "content": "<host_context>Environment</host_context>", "timestamp": 1},
                {"role": "developer", "content": "<host_context>Original catalog</host_context>", "timestamp": 2},
                {"role": "user", "content": "First request", "timestamp": 3}
            ]
        }));
        let mut updated = initial.clone();
        updated.messages.extend(context(json!({"messages": [
            {"role": "developer", "content": "<host_context>Supersedes original catalog</host_context>", "timestamp": 4}
        ]})).messages);
        let build = |context| {
            let context = resolve_transcript(context, compat.mid_system);
            let mut options = AnthropicOptions::default();
            options.stream.cache_retention = Some(CacheRetention::None);
            build_params(&model, &context, &options, &compat, false, false, false)
                .unwrap()
                .body
        };
        let first = build(initial);
        let next = build(updated);
        assert_eq!(next["system"], first["system"]);
        let before = first["messages"].as_array().unwrap();
        let after = next["messages"].as_array().unwrap();
        assert_eq!(&after[..before.len()], before);
        assert_eq!(after.len(), before.len() + 1);
        assert_eq!(after[1]["role"], "user");
        assert_eq!(
            after[1]["content"],
            "<host_context>Original catalog</host_context>"
        );
        assert_eq!(after[before.len()]["role"], "user");
        assert_eq!(
            after[before.len()]["content"],
            "<host_context>Supersedes original catalog</host_context>"
        );
    }
}
