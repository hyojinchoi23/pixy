mod auth;
mod messages;
mod request;
mod streaming;
mod threads;

use std::{sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api::{
        openai_responses_shared::{append_diagnostic, finish_stream, new_output},
        simple_options::{clamp_max_tokens_to_context, thinking_budget, thinking_budget_for_level},
        strict_tool_limits::is_strict_tool_limit_error,
    },
    models::apply_stream_auth,
    session_resources::{SessionResources, ThreadState},
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, CacheRetention, Model,
        SharedAssistantMessage, SimpleStreamOptions, StreamError, StreamOptions, ThinkingLevel,
        TranscriptContext,
    },
    utils::{
        error_body::sdk_error_message,
        event_stream::{EventSender, now_ms},
        http::{DEFAULT_TIMEOUT_MS, Fetch, HttpResponse, HttpResponseInfo, fetch_for_options},
        provider_retry::{RequestError, RetryOptions, fetch_with_http_errors},
        transcript::{get_current_tools, resolve_transcript},
    },
};

pub(crate) use auth::FederationToken;
use auth::{Federation, RequestAuth, request_auth};
use request::{Compat, RequestTemplate, build_params};
use streaming::MessageStream;

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnthropicOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub thinking_enabled: Option<bool>,
    pub thinking_budget_tokens: Option<i64>,
    pub effort: Option<String>,
    pub thinking_display: Option<String>,
    pub interleaved_thinking: Option<bool>,
    pub tool_choice: Option<Value>,
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: AnthropicOptions,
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
        let auth = apply_stream_auth(&mut model, &mut options.stream).await;
        let output = new_output(&model, &model.api, None);
        let result = async {
            auth?;
            run(&model, context, &options, &events, &output, &resources).await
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
        thinking_budgets,
    } = options;
    if base.auth.is_none() {
        request_auth(&model, &base)?;
    }
    let max = clamp_max_tokens_to_context(
        &model,
        &context,
        base.max_tokens.unwrap_or(model.max_tokens),
    );
    base.max_tokens = Some(max);
    let mut options = AnthropicOptions {
        stream: base,
        tool_choice,
        ..Default::default()
    };
    let level = reasoning.filter(|&level| level != ThinkingLevel::Off);
    options.thinking_enabled = Some(level.is_some());
    if let Some(level) = level {
        if Compat::new(&model).adaptive {
            let effort = model
                .thinking_level_map
                .get(&level)
                .and_then(Option::as_deref)
                .unwrap_or(match level {
                    ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
                    ThinkingLevel::Medium => "medium",
                    _ => "high",
                });
            options.effort = Some(effort.into());
        } else if let Some(budget) = thinking_budget_for_level(level, &thinking_budgets) {
            let max = clamp_max_tokens_to_context(
                &model,
                &context,
                max.saturating_add(budget).min(model.max_tokens),
            );
            options.stream.max_tokens = Some(max);
            options.thinking_budget_tokens =
                Some(thinking_budget(level, &thinking_budgets, max).unwrap_or_default());
        }
    }
    Ok(stream(model, context, options))
}

fn retention(options: &AnthropicOptions) -> CacheRetention {
    options.stream.cache_retention.unwrap_or_else(|| {
        if options
            .stream
            .env
            .get("PI_CACHE_RETENTION")
            .is_some_and(|value| value == "long")
        {
            CacheRetention::Long
        } else {
            CacheRetention::Short
        }
    })
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    options: &AnthropicOptions,
    events: &EventSender,
    output: &SharedAssistantMessage,
    resources: &SessionResources,
) -> Result<(), StreamError> {
    let base = &options.stream;
    let auth = request_auth(model, base)?;
    let compat = Compat::new(model);
    let context = resolve_transcript(context, compat.mid_system);
    let cache_session = base
        .session_id
        .as_deref()
        .filter(|_| retention(options) != CacheRetention::None);
    let thread_session = cache_session.filter(|_| compat.threads);
    let signal = base.signal.as_ref();
    let check_signal = || {
        if signal.is_some_and(|signal| signal.is_cancelled()) {
            Err(StreamError::named(
                "AbortError",
                "This operation was aborted",
            ))
        } else {
            Ok(())
        }
    };
    check_signal()?;
    let fetch: &dyn Fetch = match base.fetch.as_deref() {
        Some(fetch) => fetch,
        None => &fetch_for_options(base)?,
    };
    let on_response = async |response: HttpResponseInfo| {
        if let Some(hooks) = &base.hooks {
            hooks.on_response(&response, model).await?;
        }
        Ok(())
    };
    let oauth = auth.as_ref().is_some_and(RequestAuth::oauth);
    let federation = auth
        .is_none()
        .then(|| Federation::new(model, base))
        .flatten();
    let send = async |body: Value| -> Result<HttpResponse, RequestError> {
        let federated;
        let request_auth = if let Some(auth) = &auth {
            auth
        } else if let Some(config) = &federation {
            federated = RequestAuth::Federated(config.token(base, resources, fetch).await?);
            &federated
        } else {
            return Err(
                StreamError::new(format!("No API key for provider: {}", model.provider)).into(),
            );
        };
        let request = RequestTemplate::new(
            model,
            &context,
            options,
            &compat,
            request_auth,
            cache_session,
        )?
        .request(body, request_auth.federated());
        let response = fetch_with_http_errors(
            fetch,
            &request,
            RetryOptions {
                no_retry_statuses: &[],
                max_retries: base.max_retries,
                max_retry_delay_ms: base.max_retry_delay_ms,
                timeout_ms: base.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
                signal,
                error_prefix: None,
            },
            on_response,
            |status, parsed, text| {
                StreamError::named(
                    "APIError",
                    sdk_error_message(Some(status), parsed.unwrap_or(&Value::Null), text),
                )
            },
        )
        .await;
        if let (Err(error), Some(config), RequestAuth::Federated(token)) =
            (&response, &federation, request_auth)
            && error
                .response
                .as_ref()
                .is_some_and(|response| response.status == 401)
        {
            config.invalidate(resources, token).await;
        }
        response
    };

    let mut downgrade = base
        .session_id
        .as_deref()
        .is_some_and(|session| resources.strict_exceeded(session));
    let (response, threaded) = loop {
        check_signal()?;
        let built = build_params(
            model,
            &context,
            options,
            &compat,
            oauth,
            thread_session.is_some(),
            downgrade,
        )?;
        if let Some(effort) = built.effort {
            output.update(|output| {
                output
                    .metadata
                    .insert("providerThinkingLevel".into(), json!(effort))
            });
        }
        let mut body = built.body;
        if let Some(hooks) = &base.hooks {
            hooks.on_payload(&mut body, model).await?;
            if body.is_object() {
                body["stream"] = json!(true);
            }
        }
        let thread = thread_session
            .filter(|_| !base.disable_continuation)
            .and_then(|session| {
                threads::prepare(resources, model, session, &body).map(|request| (session, request))
            });
        let result = if let Some((session, request)) = thread {
            match send(request).await {
                Ok(response) => Ok((response, Some((session, body)))),
                Err(error) => match thread_recovery(
                    &error,
                    signal.is_some_and(|signal| signal.is_cancelled()),
                ) {
                    Some((new_thread, reason)) => {
                        diagnostic(
                            output,
                            "anthropic_thread_fallback",
                            &error.error.message,
                            &reason,
                        );
                        if new_thread {
                            send(threads::create(&body))
                                .await
                                .map(|response| (response, Some((session, body))))
                        } else {
                            send(body).await.map(|response| {
                                resources.set_thread(session, ThreadState::Off);
                                (response, None)
                            })
                        }
                    }
                    None => Err(error),
                },
            }
        } else {
            send(body).await.map(|response| (response, None))
        };
        match result {
            Ok(response) => break response,
            Err(error) => {
                if !downgrade
                    && built.preferred_strict
                    && !signal.is_some_and(|signal| signal.is_cancelled())
                    && error.response.as_ref().is_some_and(|response| {
                        response.status == 400
                            && response.body.as_ref().is_some_and(|body| {
                                body["error"]["type"] == "invalid_request_error"
                            })
                    })
                    && is_strict_tool_limit_error(&error.error.message)
                {
                    downgrade = true;
                    if let Some(session) = base.session_id.as_deref() {
                        resources.mark_strict_exceeded(session);
                    }
                    diagnostic(
                        output,
                        "anthropic_strict_tools_fallback",
                        &error.error.message,
                        "strict_tool_limits_exceeded",
                    );
                } else {
                    return Err(error.error);
                }
            }
        }
    };

    on_response(response.info).await?;
    events.push(AssistantMessageEvent::Start {
        partial: output.clone(),
    });
    MessageStream {
        model,
        compat: &compat,
        output,
        events,
        tools: &get_current_tools(&context.messages),
        oauth,
    }
    .read(response.body, base)
    .await?;
    if let Some((session, body)) = threaded {
        output.read(|output| {
            threads::record(resources, model, session, &body, output, oauth, &compat)
        })?;
    }
    Ok(())
}

fn thread_recovery(error: &RequestError, aborted: bool) -> Option<(bool, String)> {
    let response = error.response.as_ref().filter(|_| !aborted)?;
    let code = response
        .body
        .as_ref()
        .and_then(|body| body["error"]["details"]["error_code"].as_str());
    match code {
        Some(
            code @ ("thread_not_found"
            | "thread_already_continued"
            | "thread_continue_in_flight"
            | "thread_fingerprint_mismatch"),
        ) => Some((true, code.into())),
        Some("thread_unsupported_request") => Some((false, "thread_unsupported_request".into())),
        None if response.status == 400 && error.error.message.contains("thread") => {
            Some((false, response.status.to_string()))
        }
        _ => None,
    }
}

fn diagnostic(output: &SharedAssistantMessage, kind: &str, message: &str, reason: &str) {
    output.update(|output| append_diagnostic(output, json!({
        "type":kind,"timestamp":now_ms(),"error":{"message":message},"details":{"reason":reason},
    })));
}
