mod sse_request;
pub(crate) mod websocket;

pub use websocket::CodexWebSocketStats;

use std::{sync::Arc, time::Instant};

use pixy_identity::PROVIDER_DEFAULT_ORIGINATOR;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    auth::{helpers::require_api_key, oauth::openai_codex::extract_account_id},
    models::{apply_stream_auth, clamp_thinking_level},
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, CacheRetention, Model,
        SimpleStreamOptions, StreamError, StreamOptions, ThinkingLevel, TranscriptContext,
    },
    utils::{
        event_stream::now_ms,
        http::{Fetch, HttpHeaders, HttpRequest, apply_headers, fetch_for_options},
        identity::get_identity_headers,
        provider_retry::abortable,
        sse::SseStream,
        transcript::{get_declared_tools, resolve_transcript},
    },
};

use super::{
    constrained_sampling::grammar_input_properties,
    openai_prompt_cache::clamp_openai_prompt_cache_key,
    openai_responses_shared::{
        ResponsesCompat, ResponsesPrompt, ResponsesStream, append_diagnostic, finish_stream,
        json_stringify, new_output, prepare_responses_prompt,
    },
    simple_options::{clamp_max_tokens_to_context, effort_name},
};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenAICodexResponsesOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    #[serde(deserialize_with = "deserialize_effort")]
    pub reasoning_effort: Option<ThinkingLevel>,
    pub reasoning_summary: Option<String>,
    pub service_tier: Option<String>,
    pub text_verbosity: Option<String>,
    pub tool_choice: Option<Value>,
}

fn deserialize_effort<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ThinkingLevel>, D::Error> {
    let effort = Option::<String>::deserialize(deserializer)?;
    match effort.as_deref() {
        None => Ok(None),
        Some("none") => Ok(Some(ThinkingLevel::Off)),
        Some(_) => serde_json::from_value(json!(effort)).map_err(serde::de::Error::custom),
    }
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: OpenAICodexResponsesOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
    tokio::spawn(async move {
        let resources = options
            .stream
            .session_resources
            .clone()
            .or_else(|| {
                options
                    .stream
                    .auth
                    .as_ref()
                    .map(|models| models.session_resources().clone())
            })
            .unwrap_or_default();
        let applied_auth = apply_stream_auth(&mut model, &mut options.stream).await;
        let compat = ResponsesCompat::new(&model, true);
        let configured_effort = if compat.mid_effort {
            options
                .reasoning_effort
                .and_then(|effort| reasoning_effort(&model, effort))
        } else {
            None
        };
        let output = new_output(&model, "openai-codex-responses", configured_effort);
        let result = async {
            applied_auth?;
            let base = &options.stream;
            let api_key = require_api_key(&model, base)?;
            let account_id = extract_account_id(api_key)
                .ok_or_else(|| StreamError::new("Failed to extract accountId from token"))?;
            let context = resolve_transcript(context, compat.mid_convo);
            let grammar =
                grammar_input_properties(get_declared_tools(&context.messages), compat.grammar)?;
            let cache_session = base
                .session_id
                .as_deref()
                .filter(|_| base.cache_retention != Some(CacheRetention::None));
            let session_id = cache_session.map(clamp_openai_prompt_cache_key);
            let prompt = prepare_responses_prompt(
                &model,
                &context,
                &compat,
                &grammar,
                configured_effort,
                true,
            )?;
            let mut body = build_body(&model, &options, &compat, prompt, session_id.as_deref());
            if let Some(hooks) = &base.hooks {
                hooks.on_payload(&mut body, &model).await?;
            }
            let mut headers =
                build_headers(&model, base, api_key, &account_id, session_id.as_deref())?;
            let body_json = json_stringify(&body);
            if let Some(timeout) = base.websocket_connect_timeout_ms
                && (!timeout.is_finite() || timeout < 0.0)
            {
                return Err(StreamError::new(format!("Invalid timeoutMs: {timeout}")));
            }
            let transport = base
                .transport
                .as_deref()
                .filter(|transport| !transport.is_empty())
                .unwrap_or("auto");
            let signal = base.signal.as_ref();
            let mut started_events = false;
            if transport != "sse" {
                if signal.is_some_and(|signal| signal.is_cancelled()) {
                    return Err(StreamError::new("Request was aborted"));
                }
                let disabled = websocket::fallback_active(&resources, cache_session);
                if disabled {
                    websocket::record_sse_fallback(&resources, cache_session);
                } else {
                    let request_id = match session_id.clone() {
                        Some(id) => id,
                        None => resources
                            .next_uuid_v7()
                            .map_err(|error| StreamError::new(error.to_string()))?,
                    };
                    let ws_headers = websocket::websocket_headers(&headers, &request_id);
                    let mut retried_limit = false;
                    let mut retried_continuation = false;
                    let mut progress = websocket::Progress::default();
                    loop {
                        progress.started = false;
                        let attempt_result = match websocket::websocket_url(&resolve_url(
                            &model.base_url,
                        )) {
                            Ok(url) => {
                                let attempt = websocket::Attempt {
                                    model: &model,
                                    base,
                                    resources: &resources,
                                    output: &output,
                                    events: &events,
                                    grammar: &grammar,
                                    url: &url,
                                    headers: &ws_headers,
                                    body: &body,
                                    account_id: &account_id,
                                    cache_session,
                                    transport,
                                    service_tier: options.service_tier.as_deref(),
                                };
                                websocket::run(&attempt, &mut progress).await
                            }
                            Err(error) => Err(websocket::Failure::Transport(error)),
                        };
                        let failure = match attempt_result {
                            Ok(()) => return Ok(()),
                            Err(failure) => failure,
                        };
                        let aborted = signal.is_some_and(|signal| signal.is_cancelled());
                        let code = failure.code().map(str::to_owned);
                        if !aborted
                            && code.as_deref() == Some(websocket::PREVIOUS_RESPONSE_NOT_FOUND_CODE)
                            && !retried_continuation
                        {
                            retried_continuation = true;
                            continue;
                        }
                        let limit_before_start = !progress.started
                            && code.as_deref() == Some(websocket::CONNECTION_LIMIT_CODE);
                        if !aborted && limit_before_start && !retried_limit {
                            retried_limit = true;
                            continue;
                        }
                        let transport_failure = matches!(failure, websocket::Failure::Transport(_));
                        if aborted || (!transport_failure && !limit_before_start) {
                            return Err(failure.into_error());
                        }
                        let error = failure.into_error();
                        let mut details = json!({
                            "configuredTransport": transport,
                            "eventsEmitted": progress.started,
                            "phase": if progress.started { "after_message_stream_start" } else { "before_message_stream_start" },
                            "requestBytes": body_json.len(),
                        });
                        if !progress.started {
                            details["fallbackTransport"] = json!("sse");
                        }
                        output.update(|output| {
                            append_diagnostic(
                                output,
                                json!({
                                    "type": "provider_transport_failure", "timestamp": now_ms(),
                                    "error": {"name": error.name, "message": error.message},
                                    "details": details,
                                }),
                            )
                        });
                        websocket::record_failure(&resources, cache_session, &error);
                        if progress.started {
                            return Err(error);
                        }
                        websocket::record_sse_fallback(&resources, cache_session);
                        started_events = progress.start_emitted;
                        break;
                    }
                }
            }
            let body_bytes = match zstd::bulk::compress(body_json.as_bytes(), 3) {
                Ok(bytes) => {
                    headers.insert("content-encoding".into(), "zstd".into());
                    bytes.into()
                }
                Err(_) => body_json.into(),
            };
            let request = HttpRequest {
                method: "POST".into(),
                url: resolve_url(&model.base_url),
                headers,
                body,
                body_bytes: Some(body_bytes),
            };
            let fetch: &dyn Fetch = match base.fetch.as_deref() {
                Some(fetch) => fetch,
                None => &fetch_for_options(base)?,
            };
            let response = sse_request::fetch(fetch, &request, &model, base).await?;
            let body = response
                .body
                .ok_or_else(|| StreamError::new("No response body"))?;
            if !started_events {
                events.push(AssistantMessageEvent::Start {
                    partial: output.clone(),
                });
            }
            let mut yielded = false;
            let mut sse = SseStream::codex(body);
            let mut responses = ResponsesStream::new(&model, &output, &events, grammar);
            while let Some(mut event) = abortable(signal, sse.next())
                .await
                .map_err(|_| StreamError::new("Request was aborted"))??
            {
                if let Some(hooks) = &base.hooks {
                    hooks.on_provider_stream_event(&event, &model).await?;
                }
                match classify(event) {
                    Step::Fail { error, .. } => return Err(error),
                    Step::Complete(event) => {
                        responses.process(&event, options.service_tier.as_deref(), true)?;
                        break;
                    }
                    Step::Event(next) => {
                        event = next;
                        responses.process(&event, options.service_tier.as_deref(), true)?;
                    }
                }
                if !yielded && event["type"].as_str() == Some("response.created") {
                    yielded = true;
                    events.settle().await;
                }
            }
            responses.finish(true, signal.is_some_and(|signal| signal.is_cancelled()))
        }
        .await;
        finish_stream(output, events, &options.stream, started, result);
    });
    receiver
}

pub fn stream_simple(
    model: Arc<Model>,
    context: TranscriptContext,
    options: SimpleStreamOptions,
) -> Result<AssistantMessageEventStream, StreamError> {
    let SimpleStreamOptions {
        stream: mut base,
        tool_choice,
        reasoning,
        ..
    } = options;
    if base.auth.is_none() {
        require_api_key(&model, &base)?;
    }
    base.max_tokens = Some(clamp_max_tokens_to_context(
        &model,
        &context,
        base.max_tokens.unwrap_or(model.max_tokens),
    ));
    let effort = reasoning.map_or(ThinkingLevel::Off, |level| {
        clamp_thinking_level(&model, level)
    });
    let reasoning_effort = (effort != ThinkingLevel::Off || model.reasoning).then_some(effort);
    Ok(stream(
        model,
        context,
        OpenAICodexResponsesOptions {
            stream: base,
            tool_choice,
            reasoning_effort,
            ..Default::default()
        },
    ))
}

fn reasoning_effort(model: &Model, level: ThinkingLevel) -> Option<&str> {
    let mapped = model.thinking_level_map.get(&level);
    if level == ThinkingLevel::Off {
        return mapped.map_or(Some("none"), Option::as_deref);
    }
    Some(
        mapped
            .and_then(Option::as_deref)
            .unwrap_or_else(|| effort_name(level)),
    )
}

fn build_body(
    model: &Model,
    options: &OpenAICodexResponsesOptions,
    compat: &ResponsesCompat<'_>,
    prompt: ResponsesPrompt,
    session_id: Option<&str>,
) -> Value {
    let base = &options.stream;
    let verbosity = options
        .text_verbosity
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap_or("low");
    let mut body = json!({
        "model": model.id, "store": false, "stream": true, "input": prompt.input,
        "text": {"verbosity": verbosity}, "include": ["reasoning.encrypted_content"],
    });
    if let Some(id) = session_id {
        body["prompt_cache_key"] = json!(id);
    }
    body["tool_choice"] = options.tool_choice.clone().unwrap_or_else(|| json!("auto"));
    body["parallel_tool_calls"] = json!(true);
    if compat.max_output
        && let Some(max) = base.max_tokens.filter(|&max| max != 0)
    {
        body["max_output_tokens"] = json!(max.max(16));
    }
    if let Some(temperature) = base.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(tier) = &options.service_tier {
        body["service_tier"] = json!(tier);
    }
    if !prompt.tools.is_empty() {
        body["tools"] = json!(prompt.tools);
    }
    if let Some(level) = options.reasoning_effort {
        if let Some(effort) = prompt
            .effort_baseline
            .as_deref()
            .or_else(|| reasoning_effort(model, level))
        {
            body["reasoning"] = json!({"effort": effort, "summary": options.reasoning_summary.as_deref().unwrap_or("auto")});
        }
    } else if model.reasoning
        && let Some(effort) = reasoning_effort(model, ThinkingLevel::Off)
    {
        body["reasoning"] = json!({"effort": effort});
    }
    body
}

fn build_headers(
    model: &Model,
    base: &StreamOptions,
    api_key: &str,
    account_id: &str,
    session_id: Option<&str>,
) -> Result<HttpHeaders, StreamError> {
    let mut defaults = crate::types::ProviderHeaders::from([(
        "originator".into(),
        Some(PROVIDER_DEFAULT_ORIGINATOR.into()),
    )]);
    defaults.extend(get_identity_headers(model, &base.identity));
    let mut headers = HttpHeaders::new();
    apply_headers(&mut headers, defaults)?;
    apply_headers(&mut headers, model.headers.clone())?;
    apply_headers(&mut headers, base.headers.clone())?;
    apply_headers(
        &mut headers,
        crate::types::ProviderHeaders::from([
            ("authorization".into(), Some(format!("Bearer {api_key}"))),
            ("chatgpt-account-id".into(), Some(account_id.into())),
            ("openai-beta".into(), Some("responses=experimental".into())),
            ("accept".into(), Some("text/event-stream".into())),
            ("content-type".into(), Some("application/json".into())),
        ]),
    )?;
    if let Some(id) = session_id.filter(|id| !id.is_empty()) {
        apply_headers(
            &mut headers,
            crate::types::ProviderHeaders::from([
                ("session-id".into(), Some(id.into())),
                ("x-client-request-id".into(), Some(id.into())),
            ]),
        )?;
    }
    Ok(headers)
}

fn resolve_url(base_url: &str) -> String {
    let raw = if base_url.trim().is_empty() {
        "https://chatgpt.com/backend-api"
    } else {
        base_url
    };
    let base = raw.trim_end_matches('/');
    if base.ends_with("/codex/responses") {
        base.into()
    } else if base.ends_with("/codex") {
        format!("{base}/responses")
    } else {
        format!("{base}/codex/responses")
    }
}

fn event_error<'a>(event: &'a Value, field: &str) -> Option<&'a str> {
    event[field]
        .as_str()
        .or_else(|| event["error"][field].as_str())
        .filter(|value| !value.is_empty())
}

pub(super) enum Step {
    Event(Value),
    Complete(Value),
    Fail {
        code: Option<String>,
        error: StreamError,
    },
}

pub(super) fn classify(mut event: Value) -> Step {
    match event["type"].as_str() {
        Some("error") => {
            let text = event_error(&event, "message").or_else(|| event_error(&event, "code"));
            let message = text.map_or_else(|| json_stringify(&event), str::to_owned);
            let code = event_error(&event, "code").map(str::to_owned);
            Step::Fail {
                code,
                error: StreamError::new(format!("Codex error: {message}")),
            }
        }
        Some("response.failed") => {
            let message = event["response"]["error"]["message"]
                .as_str()
                .filter(|message| !message.is_empty())
                .unwrap_or("Codex response failed");
            let code = event["response"]["error"]["code"]
                .as_str()
                .filter(|code| !code.is_empty())
                .map(str::to_owned);
            Step::Fail {
                code,
                error: StreamError::new(message),
            }
        }
        Some("response.done" | "response.completed" | "response.incomplete") => {
            event["type"] = json!("response.completed");
            Step::Complete(event)
        }
        _ => Step::Event(event),
    }
}
