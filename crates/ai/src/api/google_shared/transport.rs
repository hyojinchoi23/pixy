use std::collections::VecDeque;

use bytes::Bytes;
use futures::StreamExt;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::GoogleApiError;
use crate::{
    api::openai_responses_shared::json_stringify,
    types::{
        HttpErrorDisplay, Model, ProviderHeaders, StreamError, StreamErrorInfo, StreamErrorKind,
        StreamOptions,
    },
    utils::{
        http::{Fetch, HttpBody, HttpHeaders, HttpRequest, HttpResponse, apply_headers},
        identity::get_identity_headers,
        provider_retry::abortable,
    },
};

const SDK_LABEL: &str = "google-genai-sdk/3.6.1 gl-rust";

pub(in crate::api) enum GoogleAuth {
    ApiKey(String),
    Bearer(String),
}

pub(in crate::api) struct GoogleResponse {
    pub body: Option<HttpBody>,
}

pub(in crate::api) fn request_headers(
    model: &Model,
    options: &StreamOptions,
    auth: &GoogleAuth,
) -> Result<HttpHeaders, StreamError> {
    let mut merged: IndexMap<String, (String, String)> = IndexMap::new();
    let identity = get_identity_headers(model, &options.identity);
    for source in [&identity, &model.headers, &options.headers] {
        for (name, value) in source {
            let key = name.to_lowercase();
            merged.shift_remove(&key);
            if let Some(value) = value {
                merged.insert(key, (name.clone(), value.clone()));
            }
        }
    }
    let custom: ProviderHeaders = merged
        .into_values()
        .map(|(name, value)| (name, Some(value)))
        .collect();

    let mut headers = HttpHeaders::from([
        ("user-agent".into(), SDK_LABEL.into()),
        ("x-goog-api-client".into(), SDK_LABEL.into()),
        ("content-type".into(), "application/json".into()),
    ]);
    apply_headers(&mut headers, custom)?;
    match auth {
        GoogleAuth::ApiKey(key) => {
            if key.starts_with("auth_tokens/") {
                return Err(StreamError::new(
                    "Ephemeral tokens are only supported by the live API.",
                ));
            }
            headers
                .entry("x-goog-api-key".into())
                .or_insert_with(|| key.clone());
        }
        GoogleAuth::Bearer(token) => {
            headers
                .entry("authorization".into())
                .or_insert_with(|| format!("Bearer {token}"));
        }
    }
    Ok(headers)
}

pub(in crate::api) fn t_model(model: &str, vertex: bool) -> Result<String, StreamError> {
    if model.is_empty() {
        return Err(StreamError::new("model is required and must be a string"));
    }
    if model.contains("..") || model.contains('?') || model.contains('&') {
        return Err(StreamError::new("invalid model parameter"));
    }
    if vertex {
        if ["publishers/", "projects/", "models/"]
            .iter()
            .any(|prefix| model.starts_with(prefix))
        {
            return Ok(model.to_owned());
        }
        if let Some((publisher, rest)) = model.split_once('/') {
            let name = rest.split('/').next().unwrap_or_default();
            return Ok(format!("publishers/{publisher}/models/{name}"));
        }
        return Ok(format!("publishers/google/models/{model}"));
    }
    if model.starts_with("models/") || model.starts_with("tunedModels/") {
        Ok(model.to_owned())
    } else {
        Ok(format!("models/{model}"))
    }
}

const PARENT_KEYS: [&str; 6] = [
    "serviceTier",
    "safetySettings",
    "labels",
    "cachedContent",
    "continuationToken",
    "store",
];

const GENERATION_KEYS: [&str; 20] = [
    "temperature",
    "topP",
    "topK",
    "candidateCount",
    "maxOutputTokens",
    "stopSequences",
    "responseLogprobs",
    "logprobs",
    "presencePenalty",
    "frequencyPenalty",
    "seed",
    "responseMimeType",
    "responseSchema",
    "responseJsonSchema",
    "responseModalities",
    "mediaResolution",
    "speechConfig",
    "thinkingConfig",
    "audioTranscriptionConfig",
    "imageConfig",
];

fn present<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    object.get(key).filter(|value| !value.is_null())
}

fn t_content(value: &Value) -> Result<Value, StreamError> {
    let as_part = |value: &Value| match value {
        Value::String(text) => json!({ "text": text }),
        other => other.clone(),
    };
    let content = match value {
        Value::Null => return Err(StreamError::new("ContentUnion is required")),
        Value::Object(object) if object.get("parts").is_some_and(Value::is_array) => value.clone(),
        Value::Array(parts) => {
            json!({ "role": "user", "parts": parts.iter().map(as_part).collect::<Vec<_>>() })
        }
        other => json!({ "role": "user", "parts": [as_part(other)] }),
    };
    Ok(content_to_wire(&content))
}

fn content_to_wire(content: &Value) -> Value {
    let mut wire = Map::new();
    if let Some(parts) = content.get("parts").filter(|parts| !parts.is_null()) {
        wire.insert("parts".into(), parts.clone());
    }
    if let Some(role) = content.get("role").filter(|role| !role.is_null()) {
        wire.insert("role".into(), role.clone());
    }
    Value::Object(wire)
}

pub(in crate::api) fn to_wire(
    params: &Value,
    vertex: bool,
) -> Result<(String, Value), StreamError> {
    let model = t_model(params["model"].as_str().unwrap_or_default(), vertex)?;
    let contents = params["contents"]
        .as_array()
        .filter(|contents| !contents.is_empty())
        .ok_or_else(|| StreamError::new("contents are required"))?;
    let mut body = Map::new();
    body.insert(
        "contents".into(),
        Value::Array(contents.iter().map(content_to_wire).collect()),
    );
    if let Some(config) = params["config"].as_object() {
        let mut generation = Map::new();
        if let Some(system) = present(config, "systemInstruction") {
            body.insert("systemInstruction".into(), t_content(system)?);
        }
        for key in PARENT_KEYS {
            if let Some(value) = present(config, key) {
                body.insert(key.into(), value.clone());
            }
        }
        for key in ["tools", "toolConfig"] {
            if let Some(value) = present(config, key) {
                body.insert(key.into(), value.clone());
            }
        }
        for key in GENERATION_KEYS {
            if let Some(value) = present(config, key) {
                generation.insert(key.into(), value.clone());
            }
        }
        body.insert("generationConfig".into(), Value::Object(generation));
    }
    Ok((model, Value::Object(body)))
}

pub(in crate::api) fn build_request(
    url: &str,
    headers: HttpHeaders,
    body: Value,
) -> Result<HttpRequest, StreamError> {
    let url = reqwest::Url::parse(url)
        .map_err(|_| StreamError::named("TypeError", "Invalid URL"))?
        .to_string();
    Ok(HttpRequest {
        method: "POST".into(),
        url,
        headers,
        body,
        body_bytes: None,
    })
}

fn status_text(status: u16) -> &'static str {
    reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|status| status.canonical_reason())
        .unwrap_or("")
}

pub(in crate::api) async fn send_request(
    fetch: &dyn Fetch,
    request: &HttpRequest,
    signal: Option<&CancellationToken>,
) -> Result<GoogleResponse, GoogleApiError> {
    let mut response = abortable(signal, fetch.fetch(request))
        .await
        .map_err(|_| StreamError::named("AbortError", "This operation was aborted"))??;
    let status = response.info.status;
    if (200..300).contains(&status) {
        return Ok(GoogleResponse {
            body: response.body,
        });
    }
    let content_type = response
        .info
        .headers
        .get("content-type")
        .cloned()
        .unwrap_or_default();
    let text = read_text(&mut response, signal).await?;
    let api_error = (400..600).contains(&status);
    let name = if api_error { "ApiError" } else { "Error" };
    let error = if content_type.contains("application/json") {
        let body = serde_json::from_str::<Value>(&text).map_err(|error| {
            StreamError::named("SyntaxError", format!("Unexpected token in JSON: {error}"))
        })?;
        StreamError::named(name, json_stringify(&body))
    } else {
        let body =
            json!({ "error": { "message": text, "code": status, "status": status_text(status) } });
        StreamError::named(name, json_stringify(&body)).with_info(StreamErrorInfo {
            kind: match status {
                408 => StreamErrorKind::Timeout,
                429 => StreamErrorKind::Throttled,
                _ => StreamErrorKind::Other,
            },
            status: Some(status),
            status_display: HttpErrorDisplay::Embedded,
            detail: Some(json_stringify(&body["error"]["message"])),
            prefixed: true,
            ..StreamErrorInfo::default()
        })
    };
    Err(GoogleApiError {
        error,
        status: api_error.then_some(status),
    })
}

async fn read_text(
    response: &mut HttpResponse,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let mut bytes = Vec::new();
    if let Some(body) = &mut response.body {
        while let Some(chunk) = abortable(signal, body.next())
            .await
            .map_err(|_| StreamError::named("AbortError", "This operation was aborted"))?
        {
            bytes.extend_from_slice(&chunk?);
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(in crate::api) fn stream_failure(text: &str) -> Option<StreamError> {
    let chunk: Value = serde_json::from_str(text).ok()?;
    let error = chunk.get("error").filter(|error| error.is_object())?;
    let status = match &error["status"] {
        Value::Null => "undefined".to_owned(),
        Value::String(status) => status.clone(),
        other => json_stringify(other),
    };
    let code = error["code"].as_f64()?;
    (400.0..600.0).contains(&code).then(|| {
        StreamError::named(
            "ApiError",
            format!("got status: {status}. {}", json_stringify(&chunk)),
        )
    })
}

pub(in crate::api) struct GoogleSse {
    body: HttpBody,
    buffer: Vec<u8>,
    pending: VecDeque<Result<Value, StreamError>>,
    finished: bool,
}

impl GoogleSse {
    pub(in crate::api) fn new(body: Option<HttpBody>) -> Result<Self, StreamError> {
        Ok(Self {
            body: body.ok_or_else(|| StreamError::new("Response body is empty"))?,
            buffer: Vec::new(),
            pending: VecDeque::new(),
            finished: false,
        })
    }

    pub(in crate::api) async fn next(
        &mut self,
        signal: Option<&CancellationToken>,
    ) -> Result<Option<Value>, StreamError> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return event.map(Some);
            }
            if self.finished {
                return Ok(None);
            }
            let chunk = abortable(signal, self.body.next())
                .await
                .map_err(|_| StreamError::named("AbortError", "This operation was aborted"))?;
            match chunk {
                None => {
                    self.finished = true;
                    if !String::from_utf8_lossy(&self.buffer).trim().is_empty() {
                        return Err(StreamError::new("Incomplete JSON segment at the end"));
                    }
                }
                Some(chunk) => self.push(&chunk?)?,
            }
        }
    }

    fn push(&mut self, chunk: &Bytes) -> Result<(), StreamError> {
        if let Some(error) = stream_failure(&String::from_utf8_lossy(chunk)) {
            return Err(error);
        }
        self.buffer.extend_from_slice(chunk);
        while let Some((index, length)) = next_delimiter(&self.buffer) {
            let event = String::from_utf8_lossy(&self.buffer[..index]).into_owned();
            self.buffer.drain(..index + length);
            let Some(payload) = event.trim().strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if let Some(error) = stream_failure(payload) {
                self.pending.push_back(Err(error));
                continue;
            }
            self.pending
                .push_back(serde_json::from_str(payload).map_err(|error| {
                    StreamError::named("SyntaxError", format!("Unexpected token in JSON: {error}"))
                }));
        }
        Ok(())
    }
}

fn next_delimiter(buffer: &[u8]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for delimiter in [&b"\n\n"[..], b"\r\r", b"\r\n\r\n"] {
        if let Some(index) = buffer
            .windows(delimiter.len())
            .position(|window| window == delimiter)
            && best.is_none_or(|(best_index, _)| index < best_index)
        {
            best = Some((index, delimiter.len()));
        }
    }
    best
}
