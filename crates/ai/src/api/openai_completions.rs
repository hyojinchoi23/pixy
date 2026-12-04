mod messages;
mod request;
mod streaming;

use std::{sync::Arc, time::Instant};

use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    api::{
        constrained_sampling::grammar_input_properties,
        simple_options::{clamp_max_tokens_to_context, resolve_sampling_params},
    },
    auth::helpers::get_client_api_key,
    models::{apply_stream_auth, clamp_thinking_level},
    providers::compat_schema::ResolvedCompat,
    types::{
        AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Model,
        SharedAssistantMessage, SimpleStreamOptions, StopReason, StreamError, StreamOptions,
        ThinkingLevel, TranscriptContext, Usage,
    },
    utils::{
        event_stream::{EventSender, now_ms},
        http::{DEFAULT_TIMEOUT_MS, Fetch, HttpResponseInfo, fetch_for_options},
        provider_retry::{RetryOptions, abortable, fetch_with_retries},
        sse::SseStream,
        transcript::{get_declared_tools, resolve_transcript},
    },
};

use request::build_request;
use streaming::CompletionStream;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenAICompletionsOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub tool_choice: Option<Value>,
    pub reasoning_effort: Option<ThinkingLevel>,
    pub thinking_budgets: IndexMap<ThinkingLevel, i64>,
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: OpenAICompletionsOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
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
        error_info: None,
        duration_ms: None,
        metadata: Default::default(),
    });

    tokio::spawn(async move {
        let result = async {
            apply_stream_auth(&mut model, &mut options.stream).await?;
            run(&model, context, &options, &events, &output).await
        }
        .await;
        let reason = output.update(|output| {
            if let Err(error) = result {
                output.stop_reason = if options
                    .stream
                    .signal
                    .as_ref()
                    .is_some_and(|signal| signal.is_cancelled())
                {
                    StopReason::Aborted
                } else {
                    StopReason::Error
                };
                output.set_error(error);
            }
            output.duration_ms = Some((started.elapsed().as_secs_f64() * 1000.0).round() as u64);
            output.stop_reason
        });
        let event = if matches!(reason, StopReason::Error | StopReason::Aborted) {
            AssistantMessageEvent::Error {
                reason,
                error: output.clone(),
            }
        } else {
            AssistantMessageEvent::Done {
                reason,
                message: output.clone(),
            }
        };
        events.finish(event, output);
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
        get_client_api_key(&model, &base)?;
    }
    base.max_tokens = Some(clamp_max_tokens_to_context(
        &model,
        &context,
        base.max_tokens.unwrap_or(model.max_tokens),
    ));
    base.sampling_params = resolve_sampling_params(
        &model,
        reasoning.unwrap_or(ThinkingLevel::Off),
        &base.sampling_params,
    );
    let reasoning_effort = reasoning
        .map(|level| clamp_thinking_level(&model, level))
        .filter(|level| *level != ThinkingLevel::Off);
    Ok(stream(
        model,
        context,
        OpenAICompletionsOptions {
            stream: base,
            tool_choice,
            reasoning_effort,
            thinking_budgets,
        },
    ))
}

pub fn convert_messages(
    model: &Model,
    context: &TranscriptContext,
) -> Result<Vec<Value>, StreamError> {
    let compat = ResolvedCompat::for_model(model);
    let context = resolve_transcript(context.clone(), compat.supports_mid_convo_system_messages);
    let properties = grammar_input_properties(
        get_declared_tools(&context.messages),
        compat.supports_openai_grammar_tools,
    )?;
    let folded_system_messages = messages::folded_system_messages(&context, &compat);
    messages::convert_messages(
        model,
        &context,
        &compat,
        &properties,
        folded_system_messages,
    )
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    options: &OpenAICompletionsOptions,
    events: &EventSender,
    output: &SharedAssistantMessage,
) -> Result<(), StreamError> {
    let base = &options.stream;
    let api_key = get_client_api_key(model, base)?;
    let compat = ResolvedCompat::for_model(model);
    let context = resolve_transcript(context, compat.supports_mid_convo_system_messages);
    let grammar = grammar_input_properties(
        get_declared_tools(&context.messages),
        compat.supports_openai_grammar_tools,
    )?;
    let mut request = build_request(model, &context, options, &compat, &grammar, api_key)?;
    if let Some(hooks) = &base.hooks {
        hooks.on_payload(&mut request.body, model).await?;
    }
    let fetch: &dyn Fetch = match base.fetch.as_deref() {
        Some(fetch) => fetch,
        None => &fetch_for_options(base)?,
    };
    let signal = base.signal.as_ref();
    let on_response = async |response: HttpResponseInfo| {
        if let Some(hooks) = &base.hooks {
            hooks.on_response(&response, model).await?;
        }
        Ok(())
    };
    let response = fetch_with_retries(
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
    )
    .await?;
    on_response(response.info).await?;
    events.push(AssistantMessageEvent::Start {
        partial: output.clone(),
    });
    events.settle().await;
    let body = response
        .body
        .ok_or_else(|| StreamError::new("Attempted to iterate over a response with no body"))?;
    let mut sse = SseStream::new(body);
    let mut completion = CompletionStream::new(model, output, events, grammar);

    let result = async {
        loop {
            let Ok(chunk) = abortable(signal, sse.next()).await else {
                break;
            };
            let Some(chunk) = chunk? else { break };
            if let Some(hooks) = &base.hooks {
                hooks.on_provider_stream_event(&chunk, model).await?;
            }
            completion.process(&chunk);
        }
        completion.finish(
            compat.supports_finish_reason,
            signal.is_some_and(|signal| signal.is_cancelled()),
        )
    }
    .await;
    if result.is_err() {
        completion.finalize_reasoning();
    }
    result
}
