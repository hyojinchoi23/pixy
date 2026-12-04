mod messages;
mod request;
mod streaming;

use std::{sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::{
    api::{
        openai_responses_shared::{finish_stream, new_output},
        simple_options::clamp_max_tokens_to_context,
    },
    auth::helpers::require_api_key,
    models::{apply_stream_auth, clamp_thinking_level},
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, HttpErrorDisplay, Model,
        SharedAssistantMessage, SimpleStreamOptions, StopReason, StreamError, StreamErrorInfo,
        StreamErrorKind, StreamOptions, ThinkingLevel, TranscriptContext,
    },
    utils::{
        error_body::truncate_error_text,
        event_stream::EventSender,
        http::{Fetch, fetch_for_options},
        provider_retry::abortable,
        transcript::resolve_transcript,
    },
};

use request::{build_chat_payload, build_request};

const API: &str = "mistral-conversations";
const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const MAX_ERROR_BODY_CHARS: usize = 4000;

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MistralOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub tool_choice: Option<Value>,
    pub prompt_mode: Option<String>,
    pub reasoning_effort: Option<String>,
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: MistralOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
    let context = resolve_transcript(
        context,
        model
            .compat
            .as_ref()
            .and_then(|compat| compat.supports_mid_convo_system_messages)
            .unwrap_or(false),
    );
    tokio::spawn(async move {
        let auth = apply_stream_auth(&mut model, &mut options.stream).await;
        let output = new_output(&model, API, None);
        let result = async {
            auth?;
            run(&model, context, &options, &events, &output).await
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
    let reasoning = reasoning
        .map(|level| clamp_thinking_level(&model, level))
        .filter(|level| *level != ThinkingLevel::Off);
    let has_effort_map = model.reasoning && !model.thinking_level_map.is_empty();
    let reasoning_effort = if has_effort_map {
        match reasoning {
            Some(level) => Some(
                model
                    .thinking_level_map
                    .get(&level)
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| "high".to_owned()),
            ),
            None => model
                .thinking_level_map
                .get(&ThinkingLevel::Off)
                .cloned()
                .flatten(),
        }
    } else {
        None
    };
    let prompt_mode =
        (model.reasoning && !has_effort_map && reasoning.is_some()).then(|| "reasoning".to_owned());
    Ok(stream(
        model,
        context,
        MistralOptions {
            stream: base,
            tool_choice,
            prompt_mode,
            reasoning_effort,
        },
    ))
}

fn http_error(status: u16, body: &str) -> StreamError {
    let body = body.trim();
    let detail = if body.is_empty() {
        reqwest::StatusCode::from_u16(status)
            .ok()
            .and_then(|status| status.canonical_reason())
            .filter(|text| !text.is_empty())
            .map_or_else(
                || format!("Request failed with status {status}"),
                str::to_owned,
            )
    } else {
        truncate_error_text(body, MAX_ERROR_BODY_CHARS)
    };
    StreamError::new(format!("Mistral API error ({status}): {detail}")).with_info(StreamErrorInfo {
        status: Some(status),
        status_display: HttpErrorDisplay::ApiPrefix,
        detail: Some(detail),
        prefixed: true,
        ..StreamErrorInfo::default()
    })
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    options: &MistralOptions,
    events: &EventSender,
    output: &SharedAssistantMessage,
) -> Result<(), StreamError> {
    let base = &options.stream;
    let api_key = require_api_key(model, base)?;
    let mut payload = build_chat_payload(model, &context, options)?;
    if let Some(hooks) = &base.hooks {
        hooks.on_payload(&mut payload, model).await?;
    }
    let request = build_request(model, &payload, api_key, options)?;
    let fetch: &dyn Fetch = match base.fetch.as_deref() {
        Some(fetch) => fetch,
        None => &fetch_for_options(base)?,
    };
    let signal = base.signal.as_ref();
    let timeout_ms = base.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    let waited = abortable(
        signal,
        tokio::time::timeout(
            std::time::Duration::from_millis(timeout_ms),
            fetch.fetch(&request),
        ),
    )
    .await
    .map_err(|_| StreamError::named("AbortError", "This operation was aborted"))?;
    let mut response = match waited {
        Ok(response) => response?,
        Err(_) => {
            return Err(StreamError::new(format!(
                "Mistral response headers timed out after {timeout_ms}ms"
            ))
            .with_kind(StreamErrorKind::Timeout));
        }
    };
    if let Some(hooks) = &base.hooks {
        hooks.on_response(&response.info, model).await?;
    }
    if !(200..300).contains(&response.info.status) {
        let text = streaming::read_text(response.body.take(), signal).await?;
        return Err(http_error(response.info.status, &text));
    }
    let body = response
        .body
        .ok_or_else(|| StreamError::new("Mistral response has no body"))?;
    events.push(AssistantMessageEvent::Start {
        partial: output.clone(),
    });
    events.settle().await;
    streaming::consume(model, output, events, body, base).await?;

    if signal.is_some_and(|signal| signal.is_cancelled()) {
        return Err(StreamError::new("Request was aborted"));
    }
    output.read(|output| match output.stop_reason {
        StopReason::Pending => Err(StreamError::new(
            "Mistral stream ended without a finish reason",
        )
        .with_kind(StreamErrorKind::Interrupted)),
        StopReason::Aborted | StopReason::Error => {
            Err(output.stream_error("An unknown error occurred"))
        }
        _ => Ok(()),
    })
}
