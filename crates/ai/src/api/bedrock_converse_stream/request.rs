use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};

use crate::types::{
    AssistantContent, CacheRetention, ConstrainedSampling, ConstrainedSamplingConfig, Content,
    InputContent, Message, Model, ProviderEnv, StreamError, StrictSampling, ThinkingLevel, Tool,
    ToolResultMessage, TranscriptContext,
};

use super::{
    super::{
        constrained_sampling::strict_tool_parameters,
        transform_messages::{split_error_tool_result_images, transform_messages_with},
    },
    BedrockOptions,
};

pub(super) const EMPTY_TEXT_PLACEHOLDER: &str = "<empty>";
const THINKING_BINDING_CONTROLS_BETA: &str = "thinking-binding-controls-2026-08-01";

pub(super) fn env_value<'a>(env: &'a ProviderEnv, name: &str) -> Option<&'a str> {
    env.get(name)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
}

pub(super) struct Environments<'a> {
    pub explicit: &'a ProviderEnv,
    pub session: &'a ProviderEnv,
    pub working_dir: Option<&'a std::path::Path>,
    pub spawn_env: Option<&'a [(String, String)]>,
}

impl<'a> Environments<'a> {
    pub fn of(options: &'a super::BedrockOptions) -> Self {
        Self {
            explicit: &options.stream.env,
            session: &options.stream.session_env,
            working_dir: options.stream.working_dir.as_deref(),
            spawn_env: options.stream.spawn_env.as_deref().map(Vec::as_slice),
        }
    }

    pub fn explicit_value(&self, name: &str) -> Option<&'a str> {
        env_value(self.explicit, name)
    }

    pub fn session_value(&self, name: &str) -> Option<&'a str> {
        env_value(self.session, name)
    }

    pub fn value(&self, name: &str) -> Option<&'a str> {
        env_value(self.explicit, name).or_else(|| self.session_value(name))
    }
}

fn is_js_blank(text: &str) -> bool {
    text.chars().all(|character| {
        (character != '\u{85}' && character.is_whitespace()) || character == '\u{feff}'
    })
}

fn normalize_candidate(value: &str) -> String {
    let lower = value.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut separator = false;
    for character in lower.chars() {
        if character.is_whitespace() || matches!(character, '_' | '.' | ':') {
            if !separator {
                out.push('-');
            }
            separator = true;
        } else {
            out.push(character);
            separator = false;
        }
    }
    out
}

pub(super) fn match_candidates(model_id: &str, model_name: &str) -> Vec<String> {
    let mut values = vec![model_id];
    if !model_name.is_empty() {
        values.push(model_name);
    }
    values
        .into_iter()
        .flat_map(|value| [value.to_lowercase(), normalize_candidate(value)])
        .collect()
}

fn any_contains(candidates: &[String], needles: &[&str]) -> bool {
    candidates
        .iter()
        .any(|candidate| needles.iter().any(|needle| candidate.contains(needle)))
}

pub(super) fn supports_adaptive_thinking(model_id: &str, model_name: &str) -> bool {
    any_contains(
        &match_candidates(model_id, model_name),
        &[
            "opus-4-6",
            "opus-4-7",
            "opus-4-8",
            "opus-5",
            "sonnet-4-6",
            "sonnet-5",
            "haiku-5",
            "fable-5",
        ],
    )
}

const NEWER_CLAUDE: [&str; 6] = [
    "opus-4-7", "opus-4-8", "opus-5", "sonnet-5", "haiku-5", "fable-5",
];

fn supports_native_xhigh_effort(model: &Model) -> bool {
    any_contains(&match_candidates(&model.id, &model.name), &NEWER_CLAUDE)
}

fn supports_thinking_block_binding(model: &Model) -> bool {
    any_contains(&match_candidates(&model.id, &model.name), &NEWER_CLAUDE)
}

fn map_thinking_level_to_effort(model: &Model, level: ThinkingLevel) -> String {
    if level == ThinkingLevel::Xhigh && supports_native_xhigh_effort(model) {
        return "xhigh".into();
    }
    if let Some(Some(mapped)) = model.thinking_level_map.get(&level) {
        return mapped.clone();
    }
    match level {
        ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        _ => "high",
    }
    .into()
}

pub(super) fn is_anthropic_claude_model(model: &Model) -> bool {
    let id = model.id.to_lowercase();
    let name = model.name.to_lowercase();
    id.contains("anthropic.claude")
        || id.contains("anthropic/claude")
        || name.contains("anthropic.claude")
        || name.contains("anthropic/claude")
        || name.contains("claude")
}

pub(super) fn resolve_cache_retention(
    cache_retention: Option<CacheRetention>,
    env: &ProviderEnv,
) -> CacheRetention {
    cache_retention
        .or_else(|| CacheRetention::from_env(env))
        .unwrap_or_default()
}

fn supports_prompt_caching(model: &Model, env: &ProviderEnv) -> bool {
    let candidates = match_candidates(&model.id, &model.name);
    if !any_contains(&candidates, &["claude"]) {
        return env_value(env, "AWS_BEDROCK_FORCE_CACHE") == Some("1");
    }
    any_contains(&candidates, &["fable-5", "opus-5", "sonnet-5", "haiku-5"])
        || any_contains(&candidates, &["-4-"])
        || any_contains(&candidates, &["claude-3-7-sonnet"])
        || any_contains(&candidates, &["claude-3-5-haiku"])
}

fn cache_point(retention: CacheRetention) -> Value {
    if retention == CacheRetention::Long {
        json!({"cachePoint": {"type": "default", "ttl": "1h"}})
    } else {
        json!({"cachePoint": {"type": "default"}})
    }
}

pub(super) fn build_system_prompt(
    system_prompt: Option<&str>,
    model: &Model,
    retention: CacheRetention,
    env: &ProviderEnv,
) -> Option<Value> {
    let prompt = system_prompt.filter(|prompt| !prompt.is_empty())?;
    let mut blocks = vec![json!({"text": prompt})];
    if retention != CacheRetention::None && supports_prompt_caching(model, env) {
        blocks.push(cache_point(retention));
    }
    Some(Value::Array(blocks))
}

fn normalize_tool_call_id(id: &str) -> String {
    id.encode_utf16()
        .take(64)
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') => {
                char::from(byte)
            }
            _ => '_',
        })
        .collect()
}

fn text_block(text: &str) -> Option<Value> {
    (!is_js_blank(text)).then(|| json!({"text": text}))
}

fn required_text_block(text: &str) -> Value {
    text_block(text).unwrap_or_else(|| json!({"text": EMPTY_TEXT_PLACEHOLDER}))
}

fn sanitize_document(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sanitize_document).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !key.is_empty())
                .map(|(key, value)| (key.clone(), sanitize_document(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn decode_base64(data: &str) -> Option<Vec<u8>> {
    let cleaned: String = data
        .chars()
        .filter(|character| !matches!(character, ' ' | '\t' | '\n' | '\x0c' | '\r'))
        .collect();
    let trimmed = cleaned.trim_end_matches('=');
    if trimmed.len() % 4 == 1 {
        return None;
    }
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    )
    .decode(trimmed)
    .ok()
}

fn image_block(mime_type: &str, data: &str) -> Result<Value, StreamError> {
    let format = match mime_type {
        "image/jpeg" | "image/jpg" => "jpeg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        other => return Err(StreamError::new(format!("Unknown image type: {other}"))),
    };
    let bytes = decode_base64(data).ok_or_else(|| {
        StreamError::named(
            "InvalidCharacterError",
            "The string to be decoded is not correctly encoded.",
        )
    })?;
    Ok(json!({"source": {"bytes": STANDARD.encode(bytes)}, "format": format}))
}

fn convert_tool_result_content(content: &[InputContent]) -> Result<Vec<Value>, StreamError> {
    let mut result = Vec::new();
    for block in content {
        match block {
            InputContent::Image(image) => {
                result.push(json!({"image": image_block(&image.mime_type, &image.data)?}));
            }
            InputContent::Text(text) => {
                if let Some(block) = text_block(&text.text) {
                    result.push(block);
                }
            }
        }
    }
    if result.is_empty() {
        result.push(json!({"text": EMPTY_TEXT_PLACEHOLDER}));
    }
    Ok(result)
}

pub(super) fn convert_messages(
    context: &TranscriptContext,
    model: &Model,
    retention: CacheRetention,
    env: &ProviderEnv,
) -> Result<Vec<Value>, StreamError> {
    let start = usize::from(matches!(context.messages.first(), Some(Message::System(_))));
    let transformed = transform_messages_with(&context.messages[start..], model, |id, _, _| {
        normalize_tool_call_id(id)
    });
    let claude = is_anthropic_claude_model(model);
    let mut result: Vec<Value> = Vec::new();
    let mut index = 0;
    while index < transformed.len() {
        match &transformed[index] {
            Message::User(message) | Message::Developer(message) => {
                let mut content = Vec::new();
                match &message.content {
                    Content::Text(text) => content.push(required_text_block(text)),
                    Content::Blocks(blocks) => {
                        for block in blocks {
                            match block {
                                InputContent::Text(text) => {
                                    if let Some(block) = text_block(&text.text) {
                                        content.push(block);
                                    }
                                }
                                InputContent::Image(image) => content.push(
                                    json!({"image": image_block(&image.mime_type, &image.data)?}),
                                ),
                            }
                        }
                        if content.is_empty() {
                            content.push(json!({"text": EMPTY_TEXT_PLACEHOLDER}));
                        }
                    }
                }
                result.push(json!({"role": "user", "content": content}));
            }
            Message::Assistant(message) => {
                if !message.content.is_empty() {
                    let mut blocks = Vec::new();
                    for block in &message.content {
                        match block {
                            AssistantContent::Text(text) => {
                                if let Some(block) = text_block(&text.text) {
                                    blocks.push(block);
                                }
                            }
                            AssistantContent::ToolCall(call) => blocks.push(json!({"toolUse": {
                                "toolUseId": call.id,
                                "name": call.name,
                                "input": sanitize_document(&call.arguments),
                            }})),
                            AssistantContent::Thinking(thinking) => {
                                if model
                                    .compat
                                    .as_ref()
                                    .and_then(|compat| compat.supports_reasoning_replay)
                                    == Some(false)
                                {
                                    continue;
                                }
                                if thinking.redacted == Some(true) {
                                    let decoded = thinking
                                        .thinking_signature
                                        .as_deref()
                                        .filter(|signature| !signature.is_empty())
                                        .and_then(decode_base64)
                                        .filter(|bytes| !bytes.is_empty());
                                    if let Some(bytes) = decoded {
                                        blocks.push(json!({"reasoningContent": {
                                            "redactedContent": STANDARD.encode(bytes),
                                        }}));
                                    }
                                    continue;
                                }
                                if is_js_blank(&thinking.thinking) {
                                    continue;
                                }
                                if claude {
                                    match thinking.thinking_signature.as_deref() {
                                        Some(signature) if !is_js_blank(signature) => {
                                            blocks.push(
                                                json!({"reasoningContent": {"reasoningText": {
                                                    "text": thinking.thinking,
                                                    "signature": signature,
                                                }}}),
                                            );
                                        }
                                        _ => blocks.push(json!({"text": thinking.thinking})),
                                    }
                                } else {
                                    blocks.push(json!({"reasoningContent": {"reasoningText": {
                                        "text": thinking.thinking,
                                    }}}));
                                }
                            }
                        }
                    }
                    if !blocks.is_empty() {
                        result.push(json!({"role": "assistant", "content": blocks}));
                    }
                }
            }
            Message::ToolResult(_) => {
                let mut results = Vec::new();
                let mut error_images = Vec::new();
                let mut end = index;
                while let Some(Message::ToolResult(message)) = transformed.get(end) {
                    let split = claude
                        .then(|| split_error_tool_result_images(message))
                        .flatten();
                    results.push(tool_result_block(
                        message,
                        split.as_ref().map(|s| s.content.as_slice()),
                    )?);
                    if let Some(split) = split {
                        error_images.push(json!({"text": split.caption}));
                        for image in &split.images {
                            error_images.push(
                                json!({"image": image_block(&image.mime_type, &image.data)?}),
                            );
                        }
                    }
                    end += 1;
                }
                index = end - 1;
                results.extend(error_images);
                result.push(json!({"role": "user", "content": results}));
            }
            Message::System(_) => {}
        }
        index += 1;
    }
    if retention != CacheRetention::None
        && supports_prompt_caching(model, env)
        && let Some(last) = result.last_mut()
        && last["role"] == "user"
        && let Some(content) = last["content"].as_array_mut()
    {
        content.push(cache_point(retention));
    }
    Ok(result)
}

fn tool_result_block(
    message: &ToolResultMessage,
    content: Option<&[InputContent]>,
) -> Result<Value, StreamError> {
    Ok(json!({"toolResult": {
        "toolUseId": message.tool_call_id,
        "content": convert_tool_result_content(content.unwrap_or(&message.content))?,
        "status": if message.is_error { "error" } else { "success" },
    }}))
}

pub(super) struct ToolConfig {
    pub config: Option<Value>,
    pub has_preferred_strict_tools: bool,
}

fn prefers_strict(tool: &Tool) -> bool {
    matches!(
        tool.constrained_sampling,
        Some(ConstrainedSampling::Config(
            ConstrainedSamplingConfig::JsonSchema {
                strict: StrictSampling::Prefer
            }
        ))
    )
}

pub(super) fn convert_tool_config(
    tools: &[std::sync::Arc<Tool>],
    tool_choice: Option<&Value>,
    supports_strict_mode: bool,
    disable_preferred_strict_tools: bool,
) -> Result<ToolConfig, StreamError> {
    if tools.is_empty() || tool_choice.and_then(Value::as_str) == Some("none") {
        return Ok(ToolConfig {
            config: None,
            has_preferred_strict_tools: false,
        });
    }
    let mut has_preferred = false;
    let mut specs = Vec::new();
    for tool in tools {
        let preferred = prefers_strict(tool);
        let strict = if disable_preferred_strict_tools && preferred {
            None
        } else {
            strict_tool_parameters(tool, supports_strict_mode)?
        };
        if strict.is_some() && preferred {
            has_preferred = true;
        }
        let mut spec = Map::new();
        spec.insert("name".into(), json!(tool.name));
        spec.insert("description".into(), json!(tool.description));
        spec.insert(
            "inputSchema".into(),
            json!({"json": strict.clone().unwrap_or_else(|| tool.parameters.clone())}),
        );
        if strict.is_some() {
            spec.insert("strict".into(), json!(true));
        }
        specs.push(json!({"toolSpec": spec}));
    }
    let mut config = Map::new();
    config.insert("tools".into(), Value::Array(specs));
    match tool_choice {
        Some(Value::String(choice)) if choice == "auto" => {
            config.insert("toolChoice".into(), json!({"auto": {}}));
        }
        Some(Value::String(choice)) if choice == "any" => {
            config.insert("toolChoice".into(), json!({"any": {}}));
        }
        Some(choice) if choice["type"] == "tool" => {
            config.insert(
                "toolChoice".into(),
                json!({"tool": {"name": choice["name"]}}),
            );
        }
        _ => {}
    }
    Ok(ToolConfig {
        config: Some(Value::Object(config)),
        has_preferred_strict_tools: has_preferred,
    })
}

pub(super) fn map_stop_reason(
    reason: Option<&str>,
) -> (crate::types::StopReason, Option<crate::types::StreamError>) {
    use crate::types::StopReason;
    match reason {
        Some("end_turn" | "stop_sequence") => (StopReason::Stop, None),
        Some("max_tokens" | "model_context_window_exceeded") => (StopReason::Length, None),
        Some("tool_use") => (StopReason::ToolUse, None),
        Some(other) if !other.is_empty() => (
            StopReason::Error,
            Some(
                crate::types::StreamError::new(format!("Provider stopped with: {other}"))
                    .with_provider_stop(other, &["error", "malformed_response"]),
            ),
        ),
        _ => (StopReason::Error, None),
    }
}

pub(super) fn configured_region(options: &BedrockOptions) -> Option<String> {
    options
        .region
        .as_deref()
        .filter(|region| !region.is_empty())
        .or_else(|| Environments::of(options).value("AWS_REGION"))
        .or_else(|| Environments::of(options).value("AWS_DEFAULT_REGION"))
        .map(str::to_owned)
}

fn is_gov_cloud_target(model: &Model, options: &BedrockOptions) -> bool {
    if configured_region(options).is_some_and(|region| region.to_lowercase().starts_with("us-gov-"))
    {
        return true;
    }
    let id = model.id.to_lowercase();
    id.starts_with("us-gov.") || id.starts_with("arn:aws-us-gov:")
}

fn gpt_effort(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Xhigh => "xhigh",
        ThinkingLevel::Max => "max",
        ThinkingLevel::High => "high",
        ThinkingLevel::Medium => "medium",
        _ => "low",
    }
}

fn gpt_oss_effort(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => "high",
        _ => "low",
    }
}

fn default_budget(level: ThinkingLevel) -> i64 {
    match level {
        ThinkingLevel::Minimal => 1024,
        ThinkingLevel::Low => 2048,
        ThinkingLevel::Medium => 8192,
        _ => 16384,
    }
}

pub(super) fn build_additional_model_request_fields(
    model: &Model,
    options: &BedrockOptions,
) -> Option<Value> {
    if !model.reasoning {
        return None;
    }
    let candidates = match_candidates(&model.id, &model.name);
    let is_openai_gpt = any_contains(&candidates, &["gpt-"]);
    let claude = is_anthropic_claude_model(model);
    let reasoning = options
        .reasoning
        .filter(|level| *level != ThinkingLevel::Off);
    if !claude && !is_openai_gpt {
        let effort = model
            .thinking_level_map
            .get(&reasoning.unwrap_or(ThinkingLevel::Off));
        return match effort {
            Some(Some(effort)) => Some(json!({"reasoning_effort": effort})),
            _ => None,
        };
    }
    let level = reasoning?;
    if claude {
        let gov = is_gov_cloud_target(model, options);
        let display = (!gov).then(|| options.thinking_display.as_deref().unwrap_or("summarized"));
        let block_binding = !gov && supports_thinking_block_binding(model);
        let adaptive = supports_adaptive_thinking(&model.id, &model.name);
        let mut result = Map::new();
        if adaptive {
            let mut thinking = Map::new();
            thinking.insert("type".into(), json!("adaptive"));
            if let Some(display) = display {
                thinking.insert("display".into(), json!(display));
            }
            if block_binding {
                thinking.insert(
                    "block_binding".into(),
                    json!({"prefix_mismatch_behavior": "drop_block"}),
                );
            }
            result.insert("thinking".into(), Value::Object(thinking));
            result.insert(
                "output_config".into(),
                json!({"effort": map_thinking_level_to_effort(model, level)}),
            );
            if block_binding {
                result.insert(
                    "anthropic_beta".into(),
                    json!([THINKING_BINDING_CONTROLS_BETA]),
                );
            }
        } else {
            let budget_key = if matches!(level, ThinkingLevel::Xhigh | ThinkingLevel::Max) {
                ThinkingLevel::High
            } else {
                level
            };
            let budget = options
                .thinking_budgets
                .get(&budget_key)
                .copied()
                .unwrap_or_else(|| default_budget(level));
            let mut thinking = Map::new();
            thinking.insert("type".into(), json!("enabled"));
            thinking.insert("budget_tokens".into(), json!(budget));
            if let Some(display) = display {
                thinking.insert("display".into(), json!(display));
            }
            result.insert("thinking".into(), Value::Object(thinking));
            if options.interleaved_thinking.unwrap_or(true) {
                result.insert(
                    "anthropic_beta".into(),
                    json!(["interleaved-thinking-2025-05-14"]),
                );
            }
        }
        return Some(Value::Object(result));
    }
    if any_contains(&candidates, &["gpt-oss"]) {
        return Some(json!({"reasoning_effort": gpt_oss_effort(level)}));
    }
    let effort = match model.thinking_level_map.get(&level) {
        Some(Some(mapped)) => mapped.as_str(),
        _ => gpt_effort(level),
    };
    Some(json!({"reasoning": {"effort": effort}}))
}
