use std::{sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    auth::helpers::get_client_api_key,
    models::{apply_stream_auth, clamp_thinking_level},
    providers::{
        compat_schema::{RequestTarget, SessionAffinityFormat, prompt_cache_key_override},
        registration::{DynamicRequestHeaders, builtin_provider},
    },
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, CacheRetention, Model,
        SimpleStreamOptions, StreamError, StreamOptions, ThinkingLevel, TranscriptContext,
    },
    utils::{
        http::{
            DEFAULT_TIMEOUT_MS, Fetch, HttpRequest, HttpResponseInfo, apply_headers, build_sdk_url,
            fetch_for_options, sdk_headers,
        },
        provider_retry::{RetryOptions, abortable, fetch_with_retries},
        sse::SseStream,
        transcript::{get_declared_tools, resolve_transcript},
    },
};

use super::{
    constrained_sampling::grammar_input_properties,
    github_copilot_headers::build_copilot_dynamic_headers,
    openai_prompt_cache::{cache_retention, clamp_openai_prompt_cache_key},
    openai_responses_shared::{
        ResponsesCompat, ResponsesPrompt, ResponsesStream, finish_stream, json_stringify,
        new_output, prepare_responses_prompt,
    },
    simple_options::{clamp_max_tokens_to_context, effort_name, resolve_sampling_params},
};

pub(crate) const COPILOT_DYNAMIC_HEADERS: DynamicRequestHeaders = build_copilot_dynamic_headers;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenAIResponsesOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub reasoning_effort: Option<ThinkingLevel>,
    pub reasoning_summary: Option<String>,
    pub service_tier: Option<String>,
    pub tool_choice: Option<Value>,
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: OpenAIResponsesOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
    tokio::spawn(async move {
        let applied_auth = apply_stream_auth(&mut model, &mut options.stream).await;
        let compat = ResponsesCompat::new(&model, false);
        let configuration_effort = configuration_update_effort(&model, &options, &compat);
        let output = new_output(&model, &model.api, configuration_effort);
        let mut result = async {
            applied_auth?;
            let base = &options.stream;
            let api_key = get_client_api_key(&model, base)?;
            let context = resolve_transcript(context, compat.mid_convo);
            let grammar =
                grammar_input_properties(get_declared_tools(&context.messages), compat.grammar)?;
            let prompt = prepare_responses_prompt(
                &model,
                &context,
                &compat,
                &grammar,
                configuration_effort,
                false,
            )?;
            let retention = cache_retention(base);
            let mut body = build_params(
                &model,
                &options,
                &compat,
                retention,
                prompt,
                configuration_effort,
            );
            if let Some(hooks) = &base.hooks {
                hooks.on_payload(&mut body, &model).await?;
            }
            let request = build_request(&model, &context, &options, api_key, retention, body)?;
            let fetch: &dyn Fetch = match base.fetch.as_deref() {
                Some(fetch) => fetch,
                None => &fetch_for_options(base)?,
            };
            let on_response = async |info: HttpResponseInfo| {
                if let Some(hooks) = &base.hooks {
                    hooks.on_response(&info, &model).await?;
                }
                Ok(())
            };
            let signal = base.signal.as_ref();
            let provider = builtin_provider(&model.provider)
                .and_then(|entry| entry.responses_error_label)
                .unwrap_or(&model.provider);
            let prefix = format!("{provider} API error");
            let response = fetch_with_retries(
                fetch,
                &request,
                RetryOptions {
                    no_retry_statuses: &[],
                    max_retries: base.max_retries,
                    max_retry_delay_ms: base.max_retry_delay_ms,
                    timeout_ms: base.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
                    signal,
                    error_prefix: Some(&prefix),
                },
                on_response,
            )
            .await?;
            on_response(response.info).await?;
            events.push(AssistantMessageEvent::Start {
                partial: output.clone(),
            });
            events.settle().await;
            let body = response.body.ok_or_else(|| {
                StreamError::new("Attempted to iterate over a response with no body")
            })?;
            let mut sse = SseStream::new(body);
            let mut responses = ResponsesStream::new(&model, &output, &events, grammar);
            loop {
                let Ok(event) = abortable(signal, sse.next()).await else {
                    break;
                };
                let Some(event) = event? else {
                    break;
                };
                if let Some(hooks) = &base.hooks {
                    hooks.on_provider_stream_event(&event, &model).await?;
                }
                responses.process(&event, options.service_tier.as_deref(), false)?;
            }
            responses.finish(false, signal.is_some_and(|signal| signal.is_cancelled()))
        }
        .await;
        if let Err(error) = &mut result {
            if error
                .message
                .contains("subscription_sharing_usage_limit_exceeded")
            {
                error
                    .message
                    .push_str("\nCheck your ChatGPT usage: https://chatgpt.com/settings/usage");
            } else if error
                .message
                .contains("subscription_sharing_workplace_individual_usage_limit_exceeded")
            {
                error.message.push_str("\nYou've reached your ChatGPT workspace's usage limit. Ask your workspace admin to increase it at admin.openai.com → Workspace → Usage limits.");
            }
        }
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
        OpenAIResponsesOptions {
            stream: base,
            tool_choice,
            reasoning_effort,
            ..Default::default()
        },
    ))
}

fn is_chatgpt_sign_in(model: &Model, options: &StreamOptions) -> bool {
    builtin_provider(&model.provider)
        .and_then(|entry| entry.responses_chatgpt_sign_in_endpoint)
        .is_some_and(|endpoint| model.base_url == endpoint)
        && options
            .api_key
            .as_deref()
            .is_some_and(|key| !key.starts_with("sk-"))
}

fn mapped_effort(model: &Model, level: ThinkingLevel) -> &str {
    model
        .thinking_level_map
        .get(&level)
        .and_then(Option::as_deref)
        .unwrap_or_else(|| effort_name(level))
}

fn configuration_update_effort<'a>(
    model: &'a Model,
    options: &OpenAIResponsesOptions,
    compat: &ResponsesCompat<'_>,
) -> Option<&'a str> {
    if compat.mid_effort && !is_chatgpt_sign_in(model, &options.stream) {
        options
            .reasoning_effort
            .map(|level| mapped_effort(model, level))
    } else {
        None
    }
}

fn build_request(
    model: &Model,
    context: &TranscriptContext,
    options: &OpenAIResponsesOptions,
    api_key: &str,
    retention: CacheRetention,
    body: Value,
) -> Result<HttpRequest, StreamError> {
    let base = &options.stream;
    let base_url = if model.base_url.is_empty() {
        "https://api.openai.com/v1"
    } else {
        &model.base_url
    };
    let mut headers = sdk_headers(api_key, base.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
    let mut defaults = crate::utils::identity::get_identity_headers(model, &base.identity);
    defaults.extend(model.headers.clone());
    if let Some(hook) =
        builtin_provider(&model.provider).and_then(|entry| entry.dynamic_request_headers)
    {
        defaults.extend(hook(&context.messages));
    }
    if retention != CacheRetention::None
        && let Some(id) = base.session_id.as_deref().filter(|id| !id.is_empty())
    {
        let target = RequestTarget::new(&model.provider, &model.base_url);
        let affinity =
            SessionAffinityFormat::resolve(model.compat.as_ref(), target.is_openrouter());
        if affinity == SessionAffinityFormat::OpenRouter {
            defaults.insert("x-session-id".into(), Some(id.into()));
        } else {
            if affinity == SessionAffinityFormat::OpenAi {
                defaults.insert("session-id".into(), Some(id.into()));
            }
            defaults.insert("x-client-request-id".into(), Some(id.into()));
        }
    }
    defaults.extend(base.headers.clone());
    apply_headers(&mut headers, defaults)?;
    headers.insert("content-type".into(), "application/json".into());
    Ok(HttpRequest {
        method: "POST".into(),
        url: build_sdk_url(base_url, "responses")?,
        headers,
        body_bytes: Some(json_stringify(&body).into()),
        body,
    })
}

fn build_params(
    model: &Model,
    options: &OpenAIResponsesOptions,
    compat: &ResponsesCompat<'_>,
    retention: CacheRetention,
    prompt: ResponsesPrompt,
    configuration_effort: Option<&str>,
) -> Value {
    let base = &options.stream;
    let mut params = json!({"model": model.id, "input": prompt.input, "stream": true});
    if retention != CacheRetention::None
        && prompt_cache_key_override(compat.flags).unwrap_or(true)
        && let Some(id) = base.session_id.as_deref()
    {
        params["prompt_cache_key"] = json!(clamp_openai_prompt_cache_key(id));
    }
    let omit = is_chatgpt_sign_in(model, base);
    let long = retention == CacheRetention::Long && compat.long_cache;
    if !omit {
        if compat.explicit_cache {
            if retention == CacheRetention::None {
                params["prompt_cache_options"] = json!({"mode": "explicit"});
            } else if long {
                params["prompt_cache_options"] = json!({"ttl": "30m"});
            }
        } else if long {
            params["prompt_cache_retention"] = json!("24h");
        }
    }
    params["store"] = json!(false);
    if !omit {
        if compat.max_output
            && let Some(max) = base.max_tokens.filter(|&max| max != 0)
        {
            params["max_output_tokens"] = json!(max.max(16));
        }
        if let Some(temperature) = base.temperature {
            params["temperature"] = json!(temperature);
        }
    }
    if let Some(tier) = &options.service_tier {
        params["service_tier"] = json!(tier);
    }
    if !prompt.tools.is_empty() {
        params["tools"] = json!(prompt.tools);
    }
    if let Some(choice) = &options.tool_choice {
        params["tool_choice"] = choice.clone();
    }
    let summary = options
        .reasoning_summary
        .as_deref()
        .filter(|summary| !summary.is_empty());
    let effort = options
        .reasoning_effort
        .or_else(|| summary.map(|_| ThinkingLevel::Medium));
    if model.reasoning {
        let provider = builtin_provider(&model.provider);
        if let Some(effort) = effort {
            let requested = options.reasoning_effort.map_or_else(
                || effort_name(effort),
                |effort| mapped_effort(model, effort),
            );
            let selected = configuration_effort.map_or(requested, |_| "medium");
            params["reasoning"] = json!({"effort": selected, "summary": summary.unwrap_or("auto")});
            params["include"] = json!(["reasoning.encrypted_content"]);
        } else if provider.is_none_or(|entry| entry.supports_responses_reasoning_off)
            && model.thinking_level_map.get(&ThinkingLevel::Off) != Some(&None)
        {
            let effort = model
                .thinking_level_map
                .get(&ThinkingLevel::Off)
                .and_then(Option::as_deref)
                .unwrap_or("none");
            params["reasoning"] = json!({"effort": effort});
        }
        if provider.is_some_and(|entry| entry.responses_include_encrypted_reasoning) {
            params["include"] = json!(["reasoning.encrypted_content"]);
        }
    }
    if let Some(params) = params.as_object_mut() {
        params.extend(resolve_sampling_params(
            model,
            effort.unwrap_or(ThinkingLevel::Off),
            &base.sampling_params,
        ));
    }
    params
}
