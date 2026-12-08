mod streaming;
mod transport;

use std::{future::Future, sync::Arc, time::Duration};

use indexmap::IndexMap;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{
        constrained_sampling::strict_tool_parameters, simple_options::effort_name,
        transform_messages::transform_messages_with,
    },
    models::clamp_thinking_level,
    types::{
        AssistantContent, Content, InputContent, InputModality, Message, Model, StopReason,
        StreamError, StreamOptions, ThinkingLevel, Tool, TranscriptContext,
    },
    utils::{
        http::HttpResponseInfo,
        provider_retry::abortable,
        text::get_system_message_text,
        transcript::{get_current_tools, resolve_transcript},
    },
};

pub(super) use streaming::consume_stream;
pub(super) use transport::{
    GoogleAuth, GoogleSse, build_request, request_headers, send_request, to_wire,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GoogleApiThinkingLevel {
    ThinkingLevelUnspecified,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolvedGoogleThinkingLevel {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl ResolvedGoogleThinkingLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GoogleThinking {
    pub enabled: bool,
    pub budget_tokens: Option<i64>,
    pub level: Option<GoogleApiThinkingLevel>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GoogleOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub tool_choice: Option<String>,
    pub thinking: Option<GoogleThinking>,
}

pub fn resolve_google_thinking_level(
    model: &Model,
    level: ThinkingLevel,
) -> Result<ResolvedGoogleThinkingLevel, StreamError> {
    let mapped = model.thinking_level_map.get(&level);
    let resolved = match mapped {
        Some(Some(value)) => value.to_lowercase(),
        _ => effort_name(level).to_owned(),
    };
    match resolved.as_str() {
        "minimal" => Ok(ResolvedGoogleThinkingLevel::Minimal),
        "low" => Ok(ResolvedGoogleThinkingLevel::Low),
        "medium" => Ok(ResolvedGoogleThinkingLevel::Medium),
        "high" => Ok(ResolvedGoogleThinkingLevel::High),
        "xhigh" => Ok(ResolvedGoogleThinkingLevel::Xhigh),
        _ => Err(StreamError::new(format!(
            "Unsupported Google thinking level mapping for {}/{}: {} -> {}",
            model.provider,
            model.id,
            effort_name(level),
            match mapped {
                None => "undefined",
                Some(None) => "null",
                Some(Some(value)) => value,
            }
        ))),
    }
}

fn digits_at(text: &str) -> Option<(u64, &str)> {
    let end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    let value = text[..end].parse().unwrap_or(u64::MAX);
    Some((value, &text[end..]))
}

fn get_gemini_major_version(model_id: &str) -> Option<u64> {
    let id = model_id.to_lowercase();
    id.match_indices("gemini").find_map(|(start, matched)| {
        let rest = &id[start + matched.len()..];
        let with_live = rest
            .strip_prefix("-live")
            .and_then(|rest| rest.strip_prefix('-'))
            .and_then(digits_at);
        let plain = rest.strip_prefix('-').and_then(digits_at);
        with_live.or(plain).map(|(major, _)| major)
    })
}

fn is_gemini_3_pro_or_flash(id: &str) -> bool {
    id.match_indices("gemini-3").any(|(start, matched)| {
        let mut rest = &id[start + matched.len()..];
        if let Some(fraction) = rest.strip_prefix('.')
            && let Some((_, after)) = digits_at(fraction)
        {
            rest = after;
        }
        rest.starts_with("-pro") || rest.starts_with("-flash")
    })
}

pub fn uses_google_thinking_level(model: &Model) -> bool {
    let id = model.id.to_lowercase();
    is_gemini_3_pro_or_flash(&id)
        || get_gemini_major_version(&id).unwrap_or(0) >= 4
        || id == "gemini-flash-latest"
        || id == "gemini-flash-lite-latest"
        || id.contains("gemma-4")
        || id.contains("gemma4")
}

pub fn to_google_thinking_level(level: ResolvedGoogleThinkingLevel) -> GoogleApiThinkingLevel {
    match level {
        ResolvedGoogleThinkingLevel::Minimal => GoogleApiThinkingLevel::Minimal,
        ResolvedGoogleThinkingLevel::Low => GoogleApiThinkingLevel::Low,
        ResolvedGoogleThinkingLevel::Medium => GoogleApiThinkingLevel::Medium,
        ResolvedGoogleThinkingLevel::High => GoogleApiThinkingLevel::High,
        ResolvedGoogleThinkingLevel::Xhigh => GoogleApiThinkingLevel::Xhigh,
    }
}

pub fn get_google_budget(
    model: &Model,
    resolved_level: ResolvedGoogleThinkingLevel,
    custom_budgets: &IndexMap<ThinkingLevel, i64>,
) -> i64 {
    let (level, key) = match resolved_level {
        ResolvedGoogleThinkingLevel::Minimal => (0, ThinkingLevel::Minimal),
        ResolvedGoogleThinkingLevel::Low => (1, ThinkingLevel::Low),
        ResolvedGoogleThinkingLevel::Medium => (2, ThinkingLevel::Medium),
        ResolvedGoogleThinkingLevel::High | ResolvedGoogleThinkingLevel::Xhigh => {
            (3, ThinkingLevel::High)
        }
    };
    if let Some(budget) = custom_budgets.get(&key) {
        return *budget;
    }
    let budgets = if model.id.contains("2.5-pro") {
        [128, 2048, 8192, 32768]
    } else if model.id.contains("2.5-flash-lite") {
        [512, 2048, 8192, 24576]
    } else if model.id.contains("2.5-flash") {
        [128, 2048, 8192, 24576]
    } else {
        return -1;
    };
    budgets[level]
}

pub fn get_disabled_google_thinking_config(model: &Model) -> Result<Value, StreamError> {
    if !uses_google_thinking_level(model) {
        return Ok(json!({ "thinkingBudget": 0 }));
    }
    let fallback = clamp_thinking_level(model, ThinkingLevel::Off);
    if fallback == ThinkingLevel::Off {
        return Ok(json!({ "thinkingBudget": 0 }));
    }
    let resolved = resolve_google_thinking_level(model, fallback)?;
    Ok(json!({ "thinkingLevel": to_google_thinking_level(resolved) }))
}

pub fn is_thinking_part(part: &Value) -> bool {
    part["thought"] == true
}

pub fn retain_thought_signature(existing: Option<&str>, incoming: Option<&str>) -> Option<String> {
    incoming
        .filter(|incoming| !incoming.is_empty())
        .or(existing)
        .map(str::to_owned)
}

fn is_valid_thought_signature(signature: &str) -> bool {
    let body = signature.trim_end_matches('=');
    !signature.is_empty()
        && signature.len().is_multiple_of(4)
        && signature.len() - body.len() <= 2
        && !body.is_empty()
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'_' | b'-'))
}

fn resolve_thought_signature(same_model: bool, signature: Option<&str>) -> Option<String> {
    signature
        .filter(|signature| same_model && is_valid_thought_signature(signature))
        .map(str::to_owned)
}

pub fn requires_tool_call_id(model_id: &str) -> bool {
    model_id.starts_with("claude-")
        || model_id.starts_with("gpt-oss-")
        || get_gemini_major_version(model_id).is_some_and(|major| major >= 3)
}

fn supports_multimodal_function_response(model_id: &str) -> bool {
    get_gemini_major_version(model_id).is_none_or(|major| major >= 3)
}

fn normalize_google_tool_call_id(id: &str) -> String {
    id.encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') => {
                char::from(byte)
            }
            _ => '_',
        })
        .take(64)
        .collect()
}

fn inline_data(image: &crate::types::ImageContent) -> Value {
    json!({ "inlineData": { "mimeType": image.mime_type, "data": image.data } })
}

pub fn convert_messages(model: &Model, context: &TranscriptContext) -> Vec<Value> {
    let collapsed = resolve_transcript(context.clone(), false);
    let conversation = match collapsed.messages.first() {
        Some(Message::System(_)) => &collapsed.messages[1..],
        _ => &collapsed.messages[..],
    };
    let needs_id = requires_tool_call_id(&model.id);
    let transformed = transform_messages_with(conversation, model, |id, _, _| {
        if needs_id {
            normalize_google_tool_call_id(id)
        } else {
            id.to_owned()
        }
    });
    let mut contents: Vec<Value> = Vec::new();

    for message in &transformed {
        match message {
            Message::User(message) | Message::Developer(message) => match &message.content {
                Content::Text(text) => {
                    contents.push(json!({ "role": "user", "parts": [{ "text": text }] }));
                }
                Content::Blocks(blocks) => {
                    let parts: Vec<Value> = blocks
                        .iter()
                        .map(|block| match block {
                            InputContent::Text(block) => json!({ "text": block.text }),
                            InputContent::Image(image) => inline_data(image),
                        })
                        .collect();
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "user", "parts": parts }));
                    }
                }
            },
            Message::Assistant(message) => {
                let same_model = message.provider == model.provider && message.model == model.id;
                let mut parts: Vec<Value> = Vec::new();
                for block in &message.content {
                    match block {
                        AssistantContent::Text(block) => {
                            let signature = resolve_thought_signature(
                                same_model,
                                block.text_signature.as_deref(),
                            );
                            if block.text.trim().is_empty() && signature.is_none() {
                                continue;
                            }
                            let mut part = json!({ "text": block.text });
                            if let Some(signature) = signature {
                                part["thoughtSignature"] = json!(signature);
                            }
                            parts.push(part);
                        }
                        AssistantContent::Thinking(block) => {
                            if same_model {
                                let signature = resolve_thought_signature(
                                    same_model,
                                    block.thinking_signature.as_deref(),
                                );
                                if block.thinking.trim().is_empty() && signature.is_none() {
                                    continue;
                                }
                                let mut part = json!({ "thought": true, "text": block.thinking });
                                if let Some(signature) = signature {
                                    part["thoughtSignature"] = json!(signature);
                                }
                                parts.push(part);
                            } else {
                                if block.thinking.trim().is_empty() {
                                    continue;
                                }
                                parts.push(json!({ "text": block.thinking }));
                            }
                        }
                        AssistantContent::ToolCall(block) => {
                            let signature = resolve_thought_signature(
                                same_model,
                                block.thought_signature.as_deref(),
                            );
                            let args = if block.arguments.is_null() {
                                json!({})
                            } else {
                                block.arguments.clone()
                            };
                            let mut call = json!({ "name": block.name, "args": args });
                            if needs_id {
                                call["id"] = json!(block.id);
                            }
                            let mut part = json!({ "functionCall": call });
                            if let Some(signature) = signature {
                                part["thoughtSignature"] = json!(signature);
                            }
                            parts.push(part);
                        }
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
            }
            Message::ToolResult(message) => {
                let text = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        InputContent::Text(block) => Some(block.text.as_str()),
                        InputContent::Image(_) => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let images: Vec<Value> = if model.input.contains(&InputModality::Image) {
                    message
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            InputContent::Image(image) => Some(inline_data(image)),
                            InputContent::Text(_) => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let has_text = !text.trim().is_empty();
                let has_images = !images.is_empty();
                let multimodal = supports_multimodal_function_response(&model.id);
                let response_value = if has_text {
                    text.as_str()
                } else if has_images {
                    "(see attached image)"
                } else {
                    ""
                };
                let mut function_response = json!({
                    "name": message.tool_name,
                    "response": if message.is_error {
                        json!({ "error": response_value })
                    } else {
                        json!({ "output": response_value })
                    },
                });
                if has_images && multimodal {
                    function_response["parts"] = json!(images);
                }
                if needs_id {
                    function_response["id"] = json!(message.tool_call_id);
                }
                let part = json!({ "functionResponse": function_response });

                let merged = contents.last_mut().is_some_and(|last| {
                    let has_response = last["role"] == "user"
                        && last["parts"].as_array().is_some_and(|parts| {
                            parts.iter().any(|part| !part["functionResponse"].is_null())
                        });
                    if has_response && let Some(parts) = last["parts"].as_array_mut() {
                        parts.push(part.clone());
                        return true;
                    }
                    false
                });
                if !merged {
                    contents.push(json!({ "role": "user", "parts": [part] }));
                }
                if has_images && !multimodal {
                    let mut parts = vec![json!({ "text": "Tool result image:" })];
                    parts.extend(images);
                    contents.push(json!({ "role": "user", "parts": parts }));
                }
            }
            Message::System(_) => {}
        }
    }
    contents
}

const META_DECLARATIONS: [&str; 8] = [
    "$schema",
    "$id",
    "$anchor",
    "$dynamicAnchor",
    "$vocabulary",
    "$comment",
    "$defs",
    "definitions",
];

const NAME_MAPS: [&str; 6] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];

const SUBSCHEMAS: [&str; 16] = [
    "additionalProperties",
    "unevaluatedProperties",
    "propertyNames",
    "items",
    "prefixItems",
    "additionalItems",
    "unevaluatedItems",
    "contains",
    "allOf",
    "anyOf",
    "oneOf",
    "not",
    "if",
    "then",
    "else",
    "contentSchema",
];

fn sanitize_for_open_api(schema: &Value) -> Value {
    let Value::Object(fields) = schema else {
        return schema.clone();
    };
    Value::Object(
        fields
            .iter()
            .filter(|(key, _)| !META_DECLARATIONS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), sanitize_for_open_api(value)))
            .collect(),
    )
}

fn rewrite_const_as_enum(schema: &Value, is_name_map: bool) -> Value {
    match schema {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| rewrite_const_as_enum(item, false))
                .collect(),
        ),
        Value::Object(fields) => {
            let mut result: Map<String, Value> = fields
                .iter()
                .map(|(key, value)| {
                    let value = if is_name_map || SUBSCHEMAS.contains(&key.as_str()) {
                        rewrite_const_as_enum(value, false)
                    } else if NAME_MAPS.contains(&key.as_str()) {
                        rewrite_const_as_enum(value, true)
                    } else {
                        value.clone()
                    };
                    (key.clone(), value)
                })
                .collect();
            if !is_name_map
                && !result.contains_key("enum")
                && result
                    .get("const")
                    .is_some_and(|value| value.is_string() || value.is_number())
                && let Some(value) = result.shift_remove("const")
            {
                result.insert("enum".into(), json!([value]));
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}

pub fn convert_tools(
    tools: &[Arc<Tool>],
    use_parameters: bool,
    supports_strict_mode: bool,
) -> Result<Option<Vec<Value>>, StreamError> {
    if tools.is_empty() {
        return Ok(None);
    }
    let declarations = tools
        .iter()
        .map(|tool| {
            let strict = strict_tool_parameters(tool, supports_strict_mode)?;
            let parameters = strict.as_ref().unwrap_or(&tool.parameters);
            let mut declaration = json!({
                "name": tool.name,
                "description": tool.description,
            });
            if use_parameters {
                declaration["parameters"] = sanitize_for_open_api(parameters);
            } else {
                declaration["parametersJsonSchema"] = rewrite_const_as_enum(parameters, false);
            }
            Ok(declaration)
        })
        .collect::<Result<Vec<_>, StreamError>>()?;
    Ok(Some(vec![json!({ "functionDeclarations": declarations })]))
}

pub fn supports_google_strict_tool_sampling(model: &Model) -> bool {
    model
        .compat
        .as_ref()
        .and_then(|compat| compat.supports_strict_mode)
        .unwrap_or_else(|| get_gemini_major_version(&model.id).is_some_and(|major| major >= 3))
}

pub fn map_tool_choice(choice: &str) -> &'static str {
    match choice {
        "none" => "NONE",
        "any" => "ANY",
        _ => "AUTO",
    }
}

pub fn resolve_google_function_calling_mode(
    tools: &[Arc<Tool>],
    tool_choice: Option<&str>,
    supports_strict_mode: bool,
) -> Result<Option<&'static str>, StreamError> {
    let mut use_strict_mode = false;
    for tool in tools {
        if strict_tool_parameters(tool, supports_strict_mode)?.is_some() {
            use_strict_mode = true;
            break;
        }
    }
    let tool_choice = tool_choice.filter(|choice| !choice.is_empty());
    if let Some(choice @ ("none" | "any")) = tool_choice {
        return Ok(Some(map_tool_choice(choice)));
    }
    if use_strict_mode {
        return Ok(Some("VALIDATED"));
    }
    Ok(tool_choice.map(map_tool_choice))
}

pub fn format_google_prompt_block_error(provider_name: &str, feedback: &Value) -> String {
    let reason = feedback["blockReason"].as_str().unwrap_or("unknown reason");
    let mut details = vec![format!("{provider_name} prompt blocked: {reason}")];
    if let Some(message) = feedback["blockReasonMessage"]
        .as_str()
        .filter(|message| !message.is_empty())
    {
        details.push(message.to_owned());
    }
    if let Some(ratings) = feedback["safetyRatings"].as_array() {
        let ratings: Vec<String> = ratings
            .iter()
            .filter_map(|rating| {
                let category = rating["category"]
                    .as_str()
                    .filter(|value| !value.is_empty())?;
                Some(
                    match rating["probability"]
                        .as_str()
                        .filter(|value| !value.is_empty())
                    {
                        Some(probability) => format!("{category} ({probability})"),
                        None => category.to_owned(),
                    },
                )
            })
            .collect();
        if !ratings.is_empty() {
            details.push(format!(
                "Safety rating{}: {}",
                if ratings.len() == 1 { "" } else { "s" },
                ratings.join(", ")
            ));
        }
    }
    details.join(". ")
}

pub fn map_stop_reason(reason: &str) -> Result<StopReason, StreamError> {
    match reason {
        "STOP" => Ok(StopReason::Stop),
        "MAX_TOKENS" | "CONTINUATION" => Ok(StopReason::Length),
        "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "SAFETY"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION"
        | "IMAGE_OTHER"
        | "RECITATION"
        | "FINISH_REASON_UNSPECIFIED"
        | "OTHER"
        | "LANGUAGE"
        | "MALFORMED_FUNCTION_CALL"
        | "UNEXPECTED_TOOL_CALL"
        | "TOO_MANY_TOOL_CALLS"
        | "NO_IMAGE"
        | "MISSING_THOUGHT_SIGNATURE"
        | "MALFORMED_RESPONSE"
        | "ESCALATION"
        | "PUP_LIMITED_DISABLED"
        | "MODEL_ARMOR" => Ok(StopReason::Error),
        other => Err(StreamError::new(format!("Unhandled stop reason: {other}"))),
    }
}

#[derive(Debug)]
pub struct GoogleApiError {
    pub error: StreamError,
    pub status: Option<u16>,
}

impl From<StreamError> for GoogleApiError {
    fn from(error: StreamError) -> Self {
        Self {
            error,
            status: None,
        }
    }
}

pub struct GoogleRetryOptions<'a> {
    pub max_retries: u32,
    pub signal: Option<&'a CancellationToken>,
}

pub async fn retry_google_request<T, Req, ReqFut, Resp, RespFut>(
    mut request: Req,
    options: GoogleRetryOptions<'_>,
    mut on_response: Resp,
) -> Result<T, GoogleApiError>
where
    Req: FnMut() -> ReqFut,
    ReqFut: Future<Output = Result<T, GoogleApiError>>,
    Resp: FnMut(HttpResponseInfo) -> RespFut,
    RespFut: Future<Output = Result<(), StreamError>>,
{
    let mut remaining = options.max_retries;
    loop {
        let error = match request().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        if options.signal.is_some_and(|signal| signal.is_cancelled()) {
            return Err(StreamError::named("AbortError", "Request aborted").into());
        }
        let Some(status) = error.status else {
            return Err(error);
        };
        on_response(HttpResponseInfo {
            status,
            headers: Default::default(),
        })
        .await?;
        let retryable = matches!(status, 408 | 409 | 429 | 500..=u16::MAX);
        if remaining == 0 || !retryable {
            return Err(error);
        }
        let retry_index = options.max_retries - remaining;
        remaining -= 1;
        let delay = (0.5 * f64::from(2_u32.pow(retry_index.min(30)))).min(8.0)
            * 1000.0
            * (1.0 - rand::rng().random::<f64>() * 0.25);
        abortable(
            options.signal,
            tokio::time::sleep(Duration::from_millis(delay as u64)),
        )
        .await
        .map_err(|_| StreamError::named("AbortError", "Request aborted"))?;
    }
}

pub(super) struct GoogleParams<'a> {
    pub model: &'a Model,
    pub context: &'a TranscriptContext,
    pub stream: &'a StreamOptions,
    pub tool_choice: Option<&'a str>,
    pub thinking: Option<&'a GoogleThinking>,
}

pub(super) fn build_params(params: &GoogleParams<'_>) -> Result<Value, StreamError> {
    let GoogleParams {
        model,
        context,
        stream: options,
        tool_choice,
        thinking,
    } = params;
    let collapsed = resolve_transcript((*context).clone(), false);
    let contents = convert_messages(model, &collapsed);
    let initial_system = match collapsed.messages.first() {
        Some(Message::System(message)) => Some(message),
        _ => None,
    };
    let current_tools = get_current_tools(&collapsed.messages);

    let mut config = Map::new();
    if let Some(temperature) = options.temperature {
        config.insert("temperature".into(), json!(temperature));
    }
    if let Some(max_tokens) = options.max_tokens {
        config.insert("maxOutputTokens".into(), json!(max_tokens));
    }

    let supports_strict_mode = supports_google_strict_tool_sampling(model);
    let function_calling_mode = if current_tools.is_empty() {
        None
    } else {
        resolve_google_function_calling_mode(&current_tools, *tool_choice, supports_strict_mode)?
    };
    let system_instruction = initial_system
        .map(|message| get_system_message_text(message))
        .unwrap_or_default();
    if !system_instruction.is_empty() {
        config.insert("systemInstruction".into(), json!(system_instruction));
    }
    if !current_tools.is_empty()
        && let Some(tools) = convert_tools(&current_tools, false, supports_strict_mode)?
    {
        config.insert("tools".into(), json!(tools));
    }
    if let Some(mode) = function_calling_mode {
        config.insert(
            "toolConfig".into(),
            json!({ "functionCallingConfig": { "mode": mode } }),
        );
    }
    config.insert("automaticContinuation".into(), json!(false));

    if let Some(thinking) = thinking {
        if thinking.enabled && model.reasoning {
            let mut thinking_config = json!({ "includeThoughts": true });
            if let Some(level) = thinking.level {
                thinking_config["thinkingLevel"] = json!(level);
            } else if let Some(budget) = thinking.budget_tokens {
                thinking_config["thinkingBudget"] = json!(budget);
            }
            config.insert("thinkingConfig".into(), thinking_config);
        } else if model.reasoning && !thinking.enabled {
            config.insert(
                "thinkingConfig".into(),
                get_disabled_google_thinking_config(model)?,
            );
        }
    }

    if options
        .signal
        .as_ref()
        .is_some_and(|signal| signal.is_cancelled())
    {
        return Err(StreamError::new("Request aborted"));
    }

    Ok(json!({ "model": model.id, "contents": contents, "config": config }))
}

pub(super) fn simple_thinking(
    model: &Model,
    reasoning: Option<ThinkingLevel>,
    budgets: &IndexMap<ThinkingLevel, i64>,
) -> Result<GoogleThinking, StreamError> {
    let disabled = GoogleThinking {
        enabled: false,
        ..Default::default()
    };
    let Some(reasoning) = reasoning else {
        return Ok(disabled);
    };
    let clamped = clamp_thinking_level(model, reasoning);
    if clamped == ThinkingLevel::Off {
        return Ok(disabled);
    }
    let resolved = resolve_google_thinking_level(model, clamped)?;
    if uses_google_thinking_level(model) {
        return Ok(GoogleThinking {
            enabled: true,
            level: Some(to_google_thinking_level(resolved)),
            budget_tokens: None,
        });
    }
    Ok(GoogleThinking {
        enabled: true,
        budget_tokens: Some(get_google_budget(model, resolved, budgets)),
        level: None,
    })
}
