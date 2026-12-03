use std::{sync::Arc, time::Instant};

use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    models::{apply_stream_auth, clamp_thinking_level},
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, Model, SimpleStreamOptions,
        StreamError, StreamOptions, ThinkingLevel, TranscriptContext,
    },
    utils::{
        http::{
            DEFAULT_TIMEOUT_MS, Fetch, HttpHeaders, HttpRequest, HttpResponseInfo, apply_headers,
            build_sdk_url, fetch_for_options,
        },
        identity::get_identity_headers,
        provider_retry::{RetryOptions, abortable, fetch_with_retries},
        sse::SseStream,
        transcript::{get_declared_tools, resolve_transcript},
    },
};

use super::{
    azure_openai_config::{AzureEndpointOptions, resolve_azure_config, resolve_deployment_name},
    constrained_sampling::grammar_input_properties,
    openai_prompt_cache::clamp_openai_prompt_cache_key,
    openai_responses_shared::{
        ResponsesCompat, ResponsesPrompt, ResponsesStream, finish_stream, json_stringify,
        new_output, prepare_responses_prompt,
    },
    simple_options::{clamp_max_tokens_to_context, effort_name, resolve_sampling_params},
};

const API: &str = "azure-openai-responses";
const MIN_OUTPUT_TOKENS: i64 = 16;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AzureOpenAIResponsesOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    #[serde(flatten)]
    pub azure: AzureEndpointOptions,
    pub reasoning_effort: Option<ThinkingLevel>,
    pub tool_choice: Option<Value>,
    pub reasoning_summary: Option<String>,
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: AzureOpenAIResponsesOptions,
) -> AssistantMessageEventStream {
    let started = Instant::now();
    let (events, receiver) = AssistantMessageEventStream::channel();
    tokio::spawn(async move {
        let applied_auth = apply_stream_auth(&mut model, &mut options.stream).await;
        let output = new_output(&model, API, None);
        let result = async {
            applied_auth?;
            let base = &options.stream;
            let deployment = resolve_deployment_name(&model.id, &options.azure, &base.env);
            let api_key = base
                .api_key
                .as_deref()
                .filter(|key| !key.is_empty())
                .ok_or_else(|| {
                    StreamError::new(format!("No API key for provider: {}", model.provider))
                })?;
            let request_target = request_target(&model, &options)?;
            let mut compat = ResponsesCompat::new(&model, false);
            compat.strict = compat
                .flags
                .and_then(|flags| flags.supports_strict_mode)
                .unwrap_or(true);
            let context = resolve_transcript(context, compat.mid_convo);
            let grammar =
                grammar_input_properties(get_declared_tools(&context.messages), compat.grammar)?;
            let prompt =
                prepare_responses_prompt(&model, &context, &compat, &grammar, None, false)?;
            let mut body = build_params(&model, &options, &compat, prompt, &deployment);
            if let Some(hooks) = &base.hooks {
                hooks.on_payload(&mut body, &model).await?;
            }
            let request = build_request(&model, &options, api_key, &request_target, body)?;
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
            let response = fetch_with_retries(
                fetch,
                &request,
                RetryOptions {
                    no_retry_statuses: &[],
                    max_retries: base.max_retries,
                    max_retry_delay_ms: base.max_retry_delay_ms,
                    timeout_ms: base.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
                    signal,
                    error_prefix: Some("Azure OpenAI API error"),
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
            let mut responses =
                ResponsesStream::new(&model, &output, &events, grammar).without_tier_pricing();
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
                responses.process(&event, None, false)?;
            }
            responses.finish_with(
                "Azure OpenAI Responses stream ended without a stop reason",
                signal.is_some_and(|signal| signal.is_cancelled()),
            )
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
    if base.auth.is_none() && base.api_key.as_deref().is_none_or(str::is_empty) {
        return Err(StreamError::new(format!(
            "No API key for provider: {}",
            model.provider
        )));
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
        AzureOpenAIResponsesOptions {
            stream: base,
            tool_choice,
            reasoning_effort,
            ..Default::default()
        },
    ))
}

struct RequestTarget {
    url: String,
}

fn request_target(
    model: &Model,
    options: &AzureOpenAIResponsesOptions,
) -> Result<RequestTarget, StreamError> {
    let config = resolve_azure_config(&model.base_url, &options.azure, &options.stream.env)?;
    let built = build_sdk_url(&config.base_url, "responses")?;
    let mut url =
        reqwest::Url::parse(&built).map_err(|_| StreamError::named("TypeError", "Invalid URL"))?;
    let mut query: IndexMap<String, String> = url.query_pairs().into_owned().collect();
    query.insert("api-version".into(), config.api_version);
    url.query_pairs_mut().clear().extend_pairs(query);
    Ok(RequestTarget { url: url.into() })
}

fn build_request(
    model: &Model,
    options: &AzureOpenAIResponsesOptions,
    api_key: &str,
    target: &RequestTarget,
    body: Value,
) -> Result<HttpRequest, StreamError> {
    let base = &options.stream;
    let timeout = base.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    let mut headers = HttpHeaders::from([
        ("accept".into(), "application/json".into()),
        ("api-key".into(), api_key.into()),
        ("user-agent".into(), "AzureOpenAI/JS 7.59.0".into()),
        ("x-stainless-retry-count".into(), "0".into()),
        ("x-stainless-timeout".into(), (timeout / 1000).to_string()),
    ]);
    let mut defaults = get_identity_headers(model, &base.identity);
    defaults.extend(model.headers.clone());
    defaults.extend(base.headers.clone());
    apply_headers(&mut headers, defaults)?;
    headers.insert("content-type".into(), "application/json".into());
    Ok(HttpRequest {
        method: "POST".into(),
        url: target.url.clone(),
        headers,
        body_bytes: Some(json_stringify(&body).into()),
        body,
    })
}

fn build_params(
    model: &Model,
    options: &AzureOpenAIResponsesOptions,
    compat: &ResponsesCompat<'_>,
    prompt: ResponsesPrompt,
    deployment: &str,
) -> Value {
    let base = &options.stream;
    let mut params = json!({"model": deployment, "input": prompt.input, "stream": true});
    if compat
        .flags
        .and_then(|flags| flags.prompt_cache_key_mode.as_deref())
        != Some("disabled")
        && let Some(id) = base.session_id.as_deref()
    {
        params["prompt_cache_key"] = json!(clamp_openai_prompt_cache_key(id));
    }
    params["store"] = json!(false);
    if let Some(max) = base.max_tokens.filter(|&max| max != 0) {
        params["max_output_tokens"] = json!(max.max(MIN_OUTPUT_TOKENS));
    }
    if let Some(temperature) = base.temperature {
        params["temperature"] = json!(temperature);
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
        if let Some(effort) = effort {
            let selected = options.reasoning_effort.map_or_else(
                || effort_name(effort),
                |level| {
                    model
                        .thinking_level_map
                        .get(&level)
                        .and_then(Option::as_deref)
                        .unwrap_or_else(|| effort_name(level))
                },
            );
            params["reasoning"] = json!({"effort": selected, "summary": summary.unwrap_or("auto")});
            params["include"] = json!(["reasoning.encrypted_content"]);
        } else if model.thinking_level_map.get(&ThinkingLevel::Off) != Some(&None) {
            let off = model
                .thinking_level_map
                .get(&ThinkingLevel::Off)
                .and_then(Option::as_deref)
                .unwrap_or("none");
            params["reasoning"] = json!({"effort": off});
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
