mod adc;

use std::{sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::{
    api::{
        google_shared::{
            GoogleAuth, GoogleParams, GoogleRetryOptions, GoogleSse, GoogleThinking, build_params,
            build_request, consume_stream, request_headers, retry_google_request, send_request,
            simple_thinking, to_wire,
        },
        openai_responses_shared::{finish_stream, new_output},
        simple_options::clamp_max_tokens_to_context,
    },
    models::apply_stream_auth,
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, Model, SharedAssistantMessage,
        SimpleStreamOptions, StreamError, StreamOptions, TranscriptContext,
    },
    utils::{
        event_stream::EventSender,
        http::{Fetch, HttpResponseInfo, fetch_for_options},
    },
};

const API: &str = "google-vertex";
const API_VERSION: &str = "v1";
const GCP_VERTEX_CREDENTIALS_MARKER: &str = "gcp-vertex-credentials";

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GoogleVertexOptions {
    #[serde(flatten)]
    pub stream: StreamOptions,
    pub tool_choice: Option<String>,
    pub thinking: Option<GoogleThinking>,
    pub project: Option<String>,
    pub location: Option<String>,
    pub access_token: Option<String>,
}

pub fn stream(
    mut model: Arc<Model>,
    context: TranscriptContext,
    mut options: GoogleVertexOptions,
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
    base.max_tokens = Some(clamp_max_tokens_to_context(
        &model,
        &context,
        base.max_tokens.unwrap_or(model.max_tokens),
    ));
    let thinking = simple_thinking(&model, reasoning, &thinking_budgets)?;
    Ok(stream(
        model,
        context,
        GoogleVertexOptions {
            stream: base,
            tool_choice: tool_choice
                .as_ref()
                .and_then(Value::as_str)
                .map(str::to_owned),
            thinking: Some(thinking),
            ..Default::default()
        },
    ))
}

fn env_value<'a>(options: &'a StreamOptions, name: &str) -> Option<&'a str> {
    [&options.env, &options.session_env]
        .into_iter()
        .find_map(|env| env.get(name).map(String::as_str).filter(|v| !v.is_empty()))
}

fn resolve_api_key(options: &GoogleVertexOptions) -> Option<&str> {
    let key = options.stream.api_key.as_deref()?.trim();
    let placeholder = key.len() > 2
        && key.starts_with('<')
        && key.ends_with('>')
        && !key[1..key.len() - 1].contains('>');
    (!key.is_empty() && key != GCP_VERTEX_CREDENTIALS_MARKER && !placeholder).then_some(key)
}

fn resolve_project(options: &GoogleVertexOptions) -> Result<&str, StreamError> {
    options
        .project
        .as_deref()
        .filter(|project| !project.is_empty())
        .or_else(|| env_value(&options.stream, "GOOGLE_CLOUD_PROJECT"))
        .or_else(|| env_value(&options.stream, "GCLOUD_PROJECT"))
        .ok_or_else(|| {
            StreamError::new(
                "Vertex AI requires a project ID. Set GOOGLE_CLOUD_PROJECT/GCLOUD_PROJECT or pass project in options.",
            )
        })
}

fn resolve_location(options: &GoogleVertexOptions) -> Result<&str, StreamError> {
    options
        .location
        .as_deref()
        .filter(|location| !location.is_empty())
        .or_else(|| env_value(&options.stream, "GOOGLE_CLOUD_LOCATION"))
        .ok_or_else(|| {
            StreamError::new(
                "Vertex AI requires a location. Set GOOGLE_CLOUD_LOCATION or pass location in options.",
            )
        })
}

fn resolve_custom_base_url(base_url: &str) -> Option<&str> {
    let trimmed = base_url.trim();
    (!trimmed.is_empty() && !trimmed.contains("{location}")).then_some(trimmed)
}

fn is_api_version_segment(segment: &str) -> bool {
    let Some(rest) = segment.strip_prefix('v') else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    match rest[digits..].strip_prefix("beta") {
        Some(suffix) => suffix.bytes().all(|byte| byte.is_ascii_digit()),
        None => rest[digits..].is_empty(),
    }
}

fn base_url_includes_api_version(base_url: &str) -> bool {
    match reqwest::Url::parse(base_url) {
        Ok(url) => url.path().split('/').any(is_api_version_segment),
        Err(_) => base_url.split('/').any(is_api_version_segment),
    }
}

fn endpoint_prefix(model: &Model, scope: Option<(&str, &str)>) -> String {
    if let Some(base) = resolve_custom_base_url(&model.base_url) {
        let base = base.strip_suffix('/').unwrap_or(base);
        return if base_url_includes_api_version(base) {
            base.to_owned()
        } else {
            format!("{base}/{API_VERSION}")
        };
    }
    match scope {
        None => format!("https://aiplatform.googleapis.com/{API_VERSION}"),
        Some((project, location)) => {
            let host = match location {
                "global" => "aiplatform.googleapis.com".to_owned(),
                "us" | "eu" => format!("aiplatform.{location}.rep.googleapis.com"),
                _ => format!("{location}-aiplatform.googleapis.com"),
            };
            format!("https://{host}/{API_VERSION}/projects/{project}/locations/{location}")
        }
    }
}

async fn run(
    model: &Model,
    context: TranscriptContext,
    options: &GoogleVertexOptions,
    events: &EventSender,
    output: &SharedAssistantMessage,
) -> Result<(), StreamError> {
    let base = &options.stream;
    let fetch: &dyn Fetch = match base.fetch.as_deref() {
        Some(fetch) => fetch,
        None => &fetch_for_options(base)?,
    };
    let mut quota_project = None;
    let (auth, scope) = match resolve_api_key(options) {
        Some(key) => (GoogleAuth::ApiKey(key.to_owned()), None),
        None => {
            let project = resolve_project(options)?;
            let location = resolve_location(options)?;
            let token = match options
                .access_token
                .as_deref()
                .filter(|token| !token.is_empty())
            {
                Some(token) => token.to_owned(),
                None => {
                    let acquired = adc::acquire(base, fetch).await?;
                    quota_project = acquired.quota_project;
                    acquired.access_token
                }
            };
            (GoogleAuth::Bearer(token), Some((project, location)))
        }
    };
    let mut headers = request_headers(model, base, &auth)?;
    if let Some(project) = quota_project {
        headers
            .entry("x-goog-user-project".into())
            .or_insert(project);
    }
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
    let (model_path, body) = to_wire(&params, true)?;
    let url = format!(
        "{}/{}:streamGenerateContent?alt=sse",
        endpoint_prefix(model, scope),
        model_path
    );
    let request = build_request(&url, headers, body)?;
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
    consume_stream(model, "Google Vertex", output, events, sse, base).await
}
