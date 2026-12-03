use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{MistralOptions, messages::to_chat_messages};
use crate::{
    api::{
        constrained_sampling::strict_tool_parameters, transform_messages::transform_messages_with,
    },
    types::{CacheRetention, Model, ProviderHeaders, StreamError, Tool, TranscriptContext},
    utils::{
        hash::short_hash,
        http::{HttpHeaders, HttpRequest, apply_headers},
        identity::get_identity_headers,
        transcript::get_current_tools,
    },
};

const TOOL_CALL_ID_LENGTH: usize = 9;

pub(super) fn derive_tool_call_id(id: &str, attempt: u32) -> String {
    let normalized: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
    if attempt == 0 && normalized.len() == TOOL_CALL_ID_LENGTH {
        return normalized;
    }
    let base = if normalized.is_empty() {
        id
    } else {
        &normalized
    };
    let seed = if attempt == 0 {
        base.to_owned()
    } else {
        format!("{base}:{attempt}")
    };
    short_hash(&seed)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(TOOL_CALL_ID_LENGTH)
        .collect()
}

#[derive(Default)]
struct IdNormalizer {
    ids: HashMap<String, String>,
    owners: HashMap<String, String>,
}

impl IdNormalizer {
    fn normalize(&mut self, id: &str) -> String {
        if let Some(existing) = self.ids.get(id) {
            return existing.clone();
        }
        let mut attempt = 0;
        loop {
            let candidate = derive_tool_call_id(id, attempt);
            if self.owners.get(&candidate).is_none_or(|owner| owner == id) {
                self.ids.insert(id.to_owned(), candidate.clone());
                self.owners.insert(candidate.clone(), id.to_owned());
                return candidate;
            }
            attempt += 1;
        }
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn map_tool_choice(choice: &Value) -> Result<Value, StreamError> {
    if let Some(text) = choice.as_str()
        && matches!(text, "auto" | "none" | "any" | "required")
    {
        return Ok(choice.clone());
    }
    let function = choice.get("function").filter(|value| !value.is_null());
    let Some(function) = function else {
        return Err(StreamError::named(
            "TypeError",
            "Cannot read properties of undefined (reading 'name')",
        ));
    };
    Ok(json!({ "type": "function", "function": { "name": function["name"] } }))
}

fn to_function_tools(
    tools: &[std::sync::Arc<Tool>],
    supports_strict_mode: bool,
) -> Result<Vec<Value>, StreamError> {
    tools
        .iter()
        .map(|tool| {
            let strict = strict_tool_parameters(tool, supports_strict_mode)?;
            let is_strict = strict.is_some();
            let parameters = strict.unwrap_or_else(|| tool.parameters.clone());
            Ok(json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": parameters,
                    "strict": is_strict,
                },
            }))
        })
        .collect()
}

pub(super) fn should_use_prompt_caching(options: &MistralOptions) -> Option<&str> {
    options
        .stream
        .session_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .filter(|_| options.stream.cache_retention != Some(CacheRetention::None))
}

pub(super) fn build_chat_payload(
    model: &Model,
    context: &TranscriptContext,
    options: &MistralOptions,
) -> Result<Value, StreamError> {
    let normalizer = RefCell::new(IdNormalizer::default());
    let transformed = transform_messages_with(&context.messages, model, |id, _, _| {
        normalizer.borrow_mut().normalize(id)
    });
    let supports_images = model.input.contains(&crate::types::InputModality::Image);
    let mut payload = Map::new();
    payload.insert("model".into(), json!(model.id));
    payload.insert("stream".into(), json!(true));
    payload.insert(
        "messages".into(),
        Value::Array(to_chat_messages(&transformed, supports_images)),
    );

    let current_tools = get_current_tools(&context.messages);
    if !current_tools.is_empty() {
        let strict = model
            .compat
            .as_ref()
            .and_then(|compat| compat.supports_strict_mode)
            .unwrap_or(false);
        payload.insert(
            "tools".into(),
            Value::Array(to_function_tools(&current_tools, strict)?),
        );
    }
    if let Some(temperature) = options.stream.temperature {
        payload.insert("temperature".into(), json!(temperature));
    }
    if let Some(max_tokens) = options.stream.max_tokens {
        payload.insert("maxTokens".into(), json!(max_tokens));
    }
    if let Some(choice) = options.tool_choice.as_ref().filter(|choice| truthy(choice)) {
        payload.insert("toolChoice".into(), map_tool_choice(choice)?);
    }
    if let Some(mode) = options.prompt_mode.as_ref().filter(|mode| !mode.is_empty()) {
        payload.insert("promptMode".into(), json!(mode));
    }
    if let Some(effort) = options
        .reasoning_effort
        .as_ref()
        .filter(|effort| !effort.is_empty())
    {
        payload.insert("reasoningEffort".into(), json!(effort));
    }
    if let Some(session_id) = should_use_prompt_caching(options) {
        payload.insert("promptCacheKey".into(), json!(session_id));
    }
    Ok(Value::Object(payload))
}

const PAYLOAD_RENAMES: [(&str, &str); 12] = [
    ("topP", "top_p"),
    ("maxTokens", "max_tokens"),
    ("randomSeed", "random_seed"),
    ("responseFormat", "response_format"),
    ("toolChoice", "tool_choice"),
    ("presencePenalty", "presence_penalty"),
    ("frequencyPenalty", "frequency_penalty"),
    ("parallelToolCalls", "parallel_tool_calls"),
    ("reasoningEffort", "reasoning_effort"),
    ("promptMode", "prompt_mode"),
    ("promptCacheKey", "prompt_cache_key"),
    ("safePrompt", "safe_prompt"),
];

const CHUNK_RENAMES: [(&str, &str); 6] = [
    ("imageUrl", "image_url"),
    ("documentUrl", "document_url"),
    ("documentName", "document_name"),
    ("fileId", "file_id"),
    ("referenceIds", "reference_ids"),
    ("inputAudio", "input_audio"),
];

fn rename(record: &mut Map<String, Value>, source: &str, target: &str) {
    if let Some(value) = record.shift_remove(source) {
        record.insert(target.to_owned(), value);
    }
}

fn to_wire_message(message: &Value) -> Value {
    let mut wire = message.as_object().cloned().unwrap_or_default();
    rename(&mut wire, "toolCalls", "tool_calls");
    rename(&mut wire, "toolCallId", "tool_call_id");
    if let Some(chunks) = message["content"].as_array() {
        let chunks = chunks
            .iter()
            .map(|chunk| {
                let mut wire = chunk.as_object().cloned().unwrap_or_default();
                for (source, target) in CHUNK_RENAMES {
                    rename(&mut wire, source, target);
                }
                Value::Object(wire)
            })
            .collect();
        wire.insert("content".into(), Value::Array(chunks));
    }
    Value::Object(wire)
}

fn to_wire_payload(payload: &Value) -> Value {
    let mut wire = payload.as_object().cloned().unwrap_or_default();
    for (source, target) in PAYLOAD_RENAMES {
        rename(&mut wire, source, target);
    }
    let messages: Vec<Value> = payload["messages"]
        .as_array()
        .map(|messages| messages.iter().map(to_wire_message).collect())
        .unwrap_or_default();
    wire.insert("messages".into(), Value::Array(messages));
    if let Some(format) = wire.get("response_format").and_then(Value::as_object) {
        let mut format = format.clone();
        rename(&mut format, "jsonSchema", "json_schema");
        if let Some(schema) = format.get("json_schema").and_then(Value::as_object) {
            let mut schema = schema.clone();
            rename(&mut schema, "schemaDefinition", "schema");
            format.insert("json_schema".into(), Value::Object(schema));
        }
        wire.insert("response_format".into(), Value::Object(format));
    }
    Value::Object(wire)
}

fn has_override(overrides: &ProviderHeaders, target: &str) -> bool {
    overrides.keys().any(|name| name.to_lowercase() == target)
}

pub(super) fn build_request(
    model: &Model,
    payload: &Value,
    api_key: &str,
    options: &MistralOptions,
) -> Result<HttpRequest, StreamError> {
    let invalid = || StreamError::named("TypeError", "Invalid URL");
    let mut base = reqwest::Url::parse(&model.base_url).map_err(|_| invalid())?;
    let path = format!("{}/", base.path().trim_end_matches('/'));
    base.set_path(&path);
    let url = base.join("v1/chat/completions").map_err(|_| invalid())?;

    let base_options = &options.stream;
    let mut headers = HttpHeaders::new();
    apply_headers(
        &mut headers,
        get_identity_headers(model, &base_options.identity),
    )?;
    headers.insert("accept".into(), "text/event-stream".into());
    headers.insert("authorization".into(), format!("Bearer {api_key}"));
    headers.insert("content-type".into(), "application/json".into());
    apply_headers(&mut headers, model.headers.clone())?;
    apply_headers(&mut headers, base_options.headers.clone())?;
    let explicit_affinity = has_override(&model.headers, "x-affinity")
        || has_override(&base_options.headers, "x-affinity");
    if let Some(session_id) = should_use_prompt_caching(options)
        && !explicit_affinity
    {
        headers.insert("x-affinity".into(), session_id.to_owned());
    }
    Ok(HttpRequest {
        method: "POST".into(),
        url: url.into(),
        headers,
        body: to_wire_payload(payload),
        body_bytes: None,
    })
}
