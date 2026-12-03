use std::{sync::Arc, time::Instant};

use serde_json::Value;

use crate::{
    api::{
        google_shared::{
            GoogleAuth, GoogleParams, GoogleRetryOptions, GoogleSse, build_params, build_request,
            consume_stream, request_headers, retry_google_request, send_request, simple_thinking,
            to_wire,
        },
        openai_responses_shared::{finish_stream, new_output},
        simple_options::clamp_max_tokens_to_context,
    },
    auth::helpers::require_api_key,
    models::apply_stream_auth,
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, Model, SharedAssistantMessage,
        SimpleStreamOptions, StreamError, TranscriptContext,
    },
    utils::{
        event_stream::EventSender,
        http::{Fetch, HttpResponseInfo, fetch_for_options},
    },
};

pub use crate::api::google_shared::GoogleOptions;

const API: &str = "google-generative-ai";
const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1";

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: GoogleOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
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
        thinking_budgets,
    } = options;
    if base.auth.is_none() {
        require_api_key(&model, &base)?;
    }
    base.max_tokens = Some(clamp_max_tokens_to_context(
        &model,
        &context,
        base.max_tokens.unwrap_or(model.max_tokens),
    ));
    let thinking = simple_thinking(&model, reasoning, &thinking_budgets)?;
    Ok(stream(
        model,
        context,
        GoogleOptions {
            stream: base,
            tool_choice: tool_choice
                .as_ref()
                .and_then(Value::as_str)
                .map(str::to_owned),
            thinking: Some(thinking),
        },
    ))
}

fn endpoint_prefix(model: &Model) -> String {
    if model.base_url.is_empty() {
        DEFAULT_BASE_URL.to_owned()
    } else {
        model
            .base_url
            .strip_suffix('/')
            .unwrap_or(&model.base_url)
            .to_owned()
    }
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    options: &GoogleOptions,
    events: &EventSender,
    output: &SharedAssistantMessage,
) -> Result<(), StreamError> {
    let base = &options.stream;
    let api_key = require_api_key(model, base)?;
    let headers = request_headers(model, base, &GoogleAuth::ApiKey(api_key.to_owned()))?;
    let mut params = build_params(&GoogleParams {
        model,
        context: &context,
        stream: base,
        tool_choice: options.tool_choice.as_deref(),
        thinking: options.thinking.as_ref(),
    })?;
    if let Some(hooks) = &base.hooks {
        hooks.on_payload(&mut params, model).await?;
    }
    let (model_path, body) = to_wire(&params, false)?;
    let url = format!(
        "{}/{}:streamGenerateContent?alt=sse",
        endpoint_prefix(model),
        model_path
    );
    let request = build_request(&url, headers, body)?;
    let fetch: &dyn Fetch = match base.fetch.as_deref() {
        Some(fetch) => fetch,
        None => &fetch_for_options(base)?,
    };
    let signal = base.signal.as_ref();
    let response = retry_google_request(
        || send_request(fetch, &request, signal),
        GoogleRetryOptions {
            max_retries: base.max_retries,
            signal,
        },
        async |response: HttpResponseInfo| {
            if let Some(hooks) = &base.hooks {
                hooks.on_response(&response, model).await?;
            }
            Ok(())
        },
    )
    .await
    .map_err(|error| error.error)?;
    events.push(AssistantMessageEvent::Start {
        partial: output.clone(),
    });
    events.settle().await;
    let sse = GoogleSse::new(response.body)?;
    consume_stream(model, "Google", output, events, sse, base).await
}
