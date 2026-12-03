use std::{collections::HashMap, sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    api::openai_responses_shared::{append_diagnostic, json_stringify},
    models::apply_stream_auth,
    types::{
        AssistantContent, AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream,
        CacheRetention, Model, SharedAssistantMessage, SimpleStreamOptions, StopReason,
        StreamError, StreamOptions, TextContent, ThinkingContent, ThinkingLevel, ToolCall,
        TranscriptContext, Usage,
    },
    utils::{
        event_stream::{EventSender, now_ms},
        http::{Fetch, HttpHeaders, HttpRequest, apply_headers, fetch_for_options},
        identity::get_identity_headers,
        provider_retry::abortable,
        sse::SseStream,
        streaming_json::ToolCallArgumentsStream,
    },
};

const MAX_DIAGNOSTIC_CHARS: usize = 8192;

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PiMessagesOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub reasoning: Option<ThinkingLevel>,
    pub tool_choice: Option<Value>,
    pub debug: bool,
}

struct ResponseFailure {
    code: Option<String>,
    details: Value,
}

struct Failure {
    error: StreamError,
    response: Option<ResponseFailure>,
}

impl From<StreamError> for Box<Failure> {
    fn from(error: StreamError) -> Self {
        Box::new(Failure {
            error,
            response: None,
        })
    }
}

fn aborted() -> StreamError {
    StreamError::named("AbortError", "This operation was aborted")
}

fn truncate_diagnostic(value: &str) -> String {
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() > MAX_DIAGNOSTIC_CHARS {
        format!(
            "{}…",
            String::from_utf16_lossy(&units[..MAX_DIAGNOSTIC_CHARS])
        )
    } else {
        value.to_owned()
    }
}

fn response_failure(model: &Model, url: &str, status: u16, body: &str) -> Box<Failure> {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let error_body = parsed
        .as_ref()
        .and_then(|parsed| parsed.get("error"))
        .filter(|error| error.is_object())
        .cloned();
    let message = error_body
        .as_ref()
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str);
    let code = error_body
        .as_ref()
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let status_text = reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|status| status.canonical_reason())
        .unwrap_or_default();
    let suffix = message.unwrap_or(body);
    let code_suffix = code
        .as_ref()
        .map(|code| format!(" ({code})"))
        .unwrap_or_default();
    let mut details = Map::new();
    details.insert("version".into(), json!(1));
    details.insert("provider".into(), json!(model.provider));
    details.insert("model".into(), json!(model.id));
    details.insert("url".into(), json!(url));
    details.insert("status".into(), json!(status));
    details.insert("statusText".into(), json!(status_text));
    match &error_body {
        Some(error) => {
            details.insert("error".into(), error.clone());
        }
        None => {
            details.insert("body".into(), json!(truncate_diagnostic(body)));
        }
    }
    details.insert("timestampMs".into(), json!(now_ms()));
    Box::new(Failure {
        error: StreamError::named(
            "PiMessagesResponseError",
            format!("{status} {status_text}: {suffix}{code_suffix}"),
        ),
        response: Some(ResponseFailure {
            code,
            details: Value::Object(details),
        }),
    })
}

fn usage_from_wire(value: Option<&Value>) -> Usage {
    let mut base = serde_json::to_value(Usage::default()).unwrap_or_default();
    if let (Some(base), Some(wire)) = (base.as_object_mut(), value.and_then(Value::as_object)) {
        for (key, field) in wire {
            match (base.get_mut(key), field) {
                (Some(Value::Object(target)), Value::Object(source)) => {
                    target.extend(source.clone());
                }
                _ => {
                    base.insert(key.clone(), field.clone());
                }
            }
        }
    }
    serde_json::from_value(base).unwrap_or_default()
}

fn string_field<'a>(
    event: &'a Map<String, Value>,
    name: &str,
    kind: &str,
) -> Result<&'a str, StreamError> {
    event.get(name).and_then(Value::as_str).ok_or_else(|| {
        StreamError::new(format!("Invalid pi-messages {kind} event: missing {name}"))
    })
}

fn optional_string(event: &Map<String, Value>, name: &str) -> Option<String> {
    event.get(name).and_then(Value::as_str).map(str::to_owned)
}

struct Converter {
    output: SharedAssistantMessage,
    tool_arguments: HashMap<usize, ToolCallArgumentsStream>,
}

enum Converted {
    Event(AssistantMessageEvent),
    Terminal(AssistantMessageEvent),
    Skip,
}

fn content_index(
    event: &Map<String, Value>,
    kind: &str,
    length: usize,
) -> Result<Option<usize>, StreamError> {
    let Some(index) = event.get("contentIndex") else {
        return Ok(None);
    };
    let limit = if kind.ends_with("_start") {
        Some(length)
    } else {
        length.checked_sub(1)
    };
    let valid = index
        .as_f64()
        .filter(|number| number.is_finite() && number.fract() == 0.0 && *number >= 0.0)
        .filter(|number| limit.is_some_and(|limit| *number <= limit as f64));
    match valid {
        Some(number) => Ok(Some(number as usize)),
        None => Err(StreamError::new(format!(
            "Invalid contentIndex {} in pi-messages {kind} event",
            json_stringify(index)
        ))),
    }
}

impl Converter {
    fn new(model: &Model) -> Self {
        let output = SharedAssistantMessage::new(AssistantMessage {
            content: Vec::new(),
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Usage::default(),
            stop_reason: StopReason::Pending,
            timestamp: now_ms(),
            response_model: None,
            response_id: None,
            raw_stop_reason: None,
            error_message: None,
            duration_ms: None,
            metadata: Map::new(),
        });
        Self {
            output,
            tool_arguments: HashMap::new(),
        }
    }

    fn set_block(&self, index: usize, block: AssistantContent) {
        self.output.update(|output| {
            if index < output.content.len() {
                output.content[index] = block;
            } else {
                output.content.push(block);
            }
        });
    }

    fn convert(&mut self, event: &Value) -> Result<Converted, StreamError> {
        let Some(event) = event.as_object() else {
            return Err(StreamError::new(format!(
                "Cannot use 'in' operator to search for 'contentIndex' in {}",
                json_stringify(event)
            )));
        };
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let length = self.output.read(|output| output.content.len());
        let index = content_index(event, kind, length)?;
        let partial = self.output.clone();
        let at = || index.unwrap_or_default();
        match kind {
            "done" | "error" => self.terminal(event, kind),
            "start" => Ok(Converted::Event(AssistantMessageEvent::Start { partial })),
            "text_start" => {
                self.set_block(at(), AssistantContent::Text(TextContent::from("")));
                Ok(Converted::Event(AssistantMessageEvent::TextStart {
                    content_index: at(),
                    partial,
                }))
            }
            "text_delta" => {
                let delta = string_field(event, "delta", kind)?.to_owned();
                self.edit(at(), kind, |block| match block {
                    AssistantContent::Text(text) => {
                        text.text.push_str(&delta);
                        true
                    }
                    _ => false,
                })?;
                Ok(Converted::Event(AssistantMessageEvent::TextDelta {
                    content_index: at(),
                    delta,
                    partial,
                }))
            }
            "text_end" => {
                let content = string_field(event, "content", kind)?.to_owned();
                let signature = optional_string(event, "contentSignature");
                self.edit(at(), kind, |block| match block {
                    AssistantContent::Text(text) => {
                        text.text.clone_from(&content);
                        text.text_signature = signature.clone();
                        true
                    }
                    _ => false,
                })?;
                Ok(Converted::Event(AssistantMessageEvent::TextEnd {
                    content_index: at(),
                    content,
                    partial,
                }))
            }
            "thinking_start" => {
                self.set_block(
                    at(),
                    AssistantContent::Thinking(ThinkingContent {
                        thinking: String::new(),
                        thinking_signature: None,
                        redacted: None,
                    }),
                );
                Ok(Converted::Event(AssistantMessageEvent::ThinkingStart {
                    content_index: at(),
                    partial,
                }))
            }
            "thinking_delta" => {
                let delta = string_field(event, "delta", kind)?.to_owned();
                self.edit(at(), kind, |block| match block {
                    AssistantContent::Thinking(thinking) => {
                        thinking.thinking.push_str(&delta);
                        true
                    }
                    _ => false,
                })?;
                Ok(Converted::Event(AssistantMessageEvent::ThinkingDelta {
                    content_index: at(),
                    delta,
                    partial,
                }))
            }
            "thinking_end" => {
                let content = string_field(event, "content", kind)?.to_owned();
                let signature = optional_string(event, "contentSignature");
                let redacted = event.get("redacted").and_then(Value::as_bool);
                self.edit(at(), kind, |block| match block {
                    AssistantContent::Thinking(thinking) => {
                        thinking.thinking.clone_from(&content);
                        thinking.thinking_signature = signature.clone();
                        thinking.redacted = redacted;
                        true
                    }
                    _ => false,
                })?;
                Ok(Converted::Event(AssistantMessageEvent::ThinkingEnd {
                    content_index: at(),
                    content,
                    partial,
                }))
            }
            "toolcall_start" => {
                let id = string_field(event, "id", kind)?.to_owned();
                let name = string_field(event, "toolName", kind)?.to_owned();
                self.set_block(
                    at(),
                    AssistantContent::ToolCall(ToolCall {
                        id,
                        name,
                        arguments: json!({}),
                        thought_signature: None,
                        namespace: None,
                        arguments_error: None,
                    }),
                );
                self.tool_arguments
                    .insert(at(), ToolCallArgumentsStream::default());
                Ok(Converted::Event(AssistantMessageEvent::ToolCallStart {
                    content_index: at(),
                    partial,
                }))
            }
            "toolcall_delta" => {
                let delta = string_field(event, "delta", kind)?.to_owned();
                let snapshot = self
                    .tool_arguments
                    .get_mut(&at())
                    .and_then(|arguments| arguments.append_changed(&delta));
                if let Some(snapshot) = snapshot {
                    self.edit(at(), kind, |block| match block {
                        AssistantContent::ToolCall(call) => {
                            call.arguments = snapshot.clone();
                            true
                        }
                        _ => false,
                    })?;
                }
                Ok(Converted::Event(AssistantMessageEvent::ToolCallDelta {
                    content_index: at(),
                    delta,
                    partial,
                }))
            }
            "toolcall_end" => {
                let wire = event
                    .get("toolCall")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                self.edit(at(), kind, |block| match block {
                    AssistantContent::ToolCall(call) => {
                        overlay_tool_call(call, &wire);
                        true
                    }
                    _ => false,
                })?;
                self.tool_arguments.remove(&at());
                let tool_call = self
                    .output
                    .read(|output| output.content.get(at()).cloned())
                    .ok_or_else(|| StreamError::new("Invalid pi-messages toolcall_end event"))?;
                Ok(Converted::Event(AssistantMessageEvent::ToolCallEnd {
                    content_index: at(),
                    tool_call,
                    partial,
                }))
            }
            _ => Ok(Converted::Skip),
        }
    }

    fn edit(
        &self,
        index: usize,
        kind: &str,
        change: impl FnOnce(&mut AssistantContent) -> bool,
    ) -> Result<(), StreamError> {
        let changed = self
            .output
            .update(|output| output.content.get_mut(index).is_some_and(change));
        if changed {
            Ok(())
        } else {
            Err(StreamError::new(format!(
                "Invalid pi-messages {kind} event: block {index} has another type"
            )))
        }
    }

    fn terminal(
        &mut self,
        event: &Map<String, Value>,
        kind: &str,
    ) -> Result<Converted, StreamError> {
        let reason: StopReason =
            serde_json::from_value(event.get("reason").cloned().unwrap_or(Value::Null)).map_err(
                |_| StreamError::new(format!("Invalid pi-messages {kind} event: invalid reason")),
            )?;
        let usage = usage_from_wire(event.get("usage"));
        let response_id = optional_string(event, "responseId");
        let response_model = optional_string(event, "responseModel");
        let thinking_level = optional_string(event, "providerThinkingLevel");
        let error_message = optional_string(event, "errorMessage");
        let rewrite = event.get("rewrite").and_then(Value::as_object).cloned();
        self.output.update(|output| {
            output.stop_reason = reason;
            output.usage = usage;
            output.response_id = response_id;
            if kind == "error" {
                output.error_message = error_message;
            }
            if let Some(model) = response_model {
                output.response_model = Some(model);
            }
            if let Some(level) = thinking_level {
                output
                    .metadata
                    .insert("providerThinkingLevel".into(), json!(level));
            }
            if let Some(rewrite) = rewrite {
                append_diagnostic(
                    output,
                    json!({
                        "type": "pi_messages_rewrite",
                        "timestamp": now_ms(),
                        "details": Value::Object(rewrite),
                    }),
                );
            }
        });
        let message = self.output.clone();
        Ok(Converted::Terminal(if kind == "done" {
            AssistantMessageEvent::Done { reason, message }
        } else {
            AssistantMessageEvent::Error {
                reason,
                error: message,
            }
        }))
    }
}

fn overlay_tool_call(call: &mut ToolCall, wire: &Map<String, Value>) {
    if let Some(id) = wire.get("id").and_then(Value::as_str) {
        call.id = id.to_owned();
    }
    if let Some(name) = wire.get("name").and_then(Value::as_str) {
        call.name = name.to_owned();
    }
    if let Some(arguments) = wire.get("arguments") {
        call.arguments = arguments.clone();
    }
    for (key, slot) in [
        ("thoughtSignature", &mut call.thought_signature),
        ("namespace", &mut call.namespace),
        ("argumentsError", &mut call.arguments_error),
    ] {
        if let Some(value) = wire.get(key) {
            *slot = value.as_str().map(str::to_owned);
        }
    }
}

fn is_falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(value) => !value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number == 0.0),
        Value::String(text) => text.is_empty(),
        _ => false,
    }
}

fn resolve_cache_retention(options: &StreamOptions) -> Option<CacheRetention> {
    options.cache_retention.or_else(|| {
        options
            .env
            .get("PI_CACHE_RETENTION")
            .is_some_and(|value| value == "long")
            .then_some(CacheRetention::Long)
    })
}

fn request_url(model: &Model, debug: bool) -> Result<String, StreamError> {
    let base = format!("{}/messages", model.base_url.trim_end_matches('/'));
    let mut url =
        reqwest::Url::parse(&base).map_err(|_| StreamError::named("TypeError", "Invalid URL"))?;
    if debug {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(name, _)| name != "debug")
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let mut pairs = url.query_pairs_mut();
        pairs.clear();
        pairs.extend_pairs(kept);
        pairs.append_pair("debug", "1");
    }
    Ok(url.into())
}

fn request_payload(
    model: &Model,
    context: &TranscriptContext,
    options: &PiMessagesOptions,
) -> Value {
    let mut wire_options = Map::new();
    let base = &options.stream;
    if let Some(temperature) = base.temperature {
        wire_options.insert("temperature".into(), json!(temperature));
    }
    if let Some(max_tokens) = base.max_tokens {
        wire_options.insert("maxTokens".into(), json!(max_tokens));
    }
    if let Some(reasoning) = options.reasoning {
        wire_options.insert(
            "reasoning".into(),
            serde_json::to_value(reasoning).unwrap_or_default(),
        );
    }
    if let Some(retention) = resolve_cache_retention(base) {
        wire_options.insert(
            "cacheRetention".into(),
            serde_json::to_value(retention).unwrap_or_default(),
        );
    }
    if let Some(session_id) = &base.session_id {
        wire_options.insert("sessionId".into(), json!(session_id));
    }
    if let Some(tool_choice) = &options.tool_choice {
        wire_options.insert("toolChoice".into(), tool_choice.clone());
    }
    json!({
        "model": model.id,
        "context": serde_json::to_value(context).unwrap_or_default(),
        "options": Value::Object(wire_options),
    })
}

async fn run(
    model: &Model,
    context: &TranscriptContext,
    options: &PiMessagesOptions,
    events: &EventSender,
    converter: &mut Converter,
) -> Result<AssistantMessageEvent, Box<Failure>> {
    let base = &options.stream;
    let api_key = base
        .api_key
        .as_deref()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            StreamError::new(format!(
                "No API key provided for provider \"{}\"",
                model.provider
            ))
        })?;
    let url = request_url(model, options.debug)?;
    let mut payload = request_payload(model, context, options);
    if let Some(hooks) = &base.hooks {
        hooks.on_payload(&mut payload, model).await?;
    }
    let mut headers = HttpHeaders::new();
    apply_headers(&mut headers, get_identity_headers(model, &base.identity))?;
    headers.insert("authorization".into(), format!("Bearer {api_key}"));
    headers.insert("accept".into(), "text/event-stream".into());
    headers.insert("content-type".into(), "application/json".into());
    apply_headers(&mut headers, base.headers.clone())?;
    let request = HttpRequest {
        method: "POST".into(),
        url: url.clone(),
        headers,
        body: payload.clone(),
        body_bytes: Some(json_stringify(&payload).into()),
    };
    let fetch: Arc<dyn Fetch> = match &base.fetch {
        Some(fetch) => fetch.clone(),
        None => Arc::new(fetch_for_options(base)?),
    };
    let signal = base.signal.as_ref();
    let mut response = abortable(signal, fetch.fetch(&request))
        .await
        .map_err(|_| aborted())??;
    if let Some(hooks) = &base.hooks {
        hooks.on_response(&response.info, model).await?;
    }
    if !(200..300).contains(&response.info.status) {
        let mut bytes = Vec::new();
        if let Some(mut body) = response.body.take() {
            use futures::StreamExt;
            while let Some(chunk) = abortable(signal, body.next())
                .await
                .map_err(|_| aborted())?
            {
                bytes.extend_from_slice(&chunk?);
            }
        }
        return Err(response_failure(
            model,
            &url,
            response.info.status,
            &String::from_utf8_lossy(&bytes),
        ));
    }
    let body = response
        .body
        .ok_or_else(|| StreamError::new(format!("{} response has no body", model.provider)))?;
    let mut sse = SseStream::new(body);
    while let Some(raw) = abortable(signal, sse.next_raw())
        .await
        .map_err(|_| aborted())??
    {
        let text = raw.data.trim();
        if text.is_empty() || text == "[DONE]" {
            continue;
        }
        let wire: Value = serde_json::from_str(text)
            .map_err(|error| StreamError::named("SyntaxError", error.to_string()))?;
        if is_falsy(&wire) {
            continue;
        }
        if let Some(hooks) = &base.hooks {
            hooks.on_provider_stream_event(&wire, model).await?;
        }
        match converter.convert(&wire)? {
            Converted::Event(event) => events.push(event),
            Converted::Terminal(event) => return Ok(event),
            Converted::Skip => {}
        }
    }
    Err(StreamError::new(format!(
        "{} stream ended without a terminal event",
        model.provider
    ))
    .into())
}

fn failure_message(
    model: &Model,
    failure: Failure,
    aborted: bool,
    started: Instant,
) -> SharedAssistantMessage {
    let reason = if aborted {
        StopReason::Aborted
    } else {
        StopReason::Error
    };
    let mut message = AssistantMessage {
        content: Vec::new(),
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        usage: Usage::default(),
        stop_reason: reason,
        timestamp: now_ms(),
        response_model: None,
        response_id: None,
        raw_stop_reason: None,
        error_message: Some(failure.error.message.clone()),
        duration_ms: Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64),
        metadata: Map::new(),
    };
    if let (false, Some(response)) = (aborted, failure.response) {
        let mut error = Map::new();
        error.insert("name".into(), json!(failure.error.name));
        error.insert("message".into(), json!(failure.error.message));
        if let Some(code) = response.code {
            error.insert("code".into(), json!(code));
        }
        append_diagnostic(
            &mut message,
            json!({
                "type": "pi_messages_response_failure",
                "timestamp": now_ms(),
                "error": Value::Object(error),
                "details": response.details,
            }),
        );
    }
    SharedAssistantMessage::new(message)
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: PiMessagesOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
    tokio::spawn(async move {
        let mut converter = Converter::new(&model);
        let auth = apply_stream_auth(&mut model, &mut options.stream).await;
        let result = async {
            auth?;
            run(&model, &context, &options, &events, &mut converter).await
        }
        .await;
        match result {
            Ok(event) => {
                let message = converter.output.clone();
                message.update(|message| {
                    if message.duration_ms.is_none() {
                        message.duration_ms =
                            Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
                    }
                });
                events.finish(event, message);
            }
            Err(failure) => {
                let aborted = options
                    .stream
                    .signal
                    .as_ref()
                    .is_some_and(|signal| signal.is_cancelled());
                let message = failure_message(&model, *failure, aborted, started);
                let reason = message.read(|message| message.stop_reason);
                events.finish(
                    AssistantMessageEvent::Error {
                        reason,
                        error: message.clone(),
                    },
                    message,
                );
            }
        }
    });
    receiver
}

pub fn stream_simple(
    model: Arc<Model>,
    context: TranscriptContext,
    options: SimpleStreamOptions,
) -> Result<AssistantMessageEventStream, StreamError> {
    Ok(stream(
        model,
        context,
        PiMessagesOptions {
            stream: options.stream,
            reasoning: options.reasoning,
            tool_choice: options.tool_choice,
            debug: false,
        },
    ))
}
