use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream};
use pixy_ai::{
    api::{
        anthropic_messages::{self, AnthropicOptions},
        azure_openai_responses::{self, AzureOpenAIResponsesOptions},
        bedrock_converse_stream::{self, BedrockOptions},
        google_generative_ai::{self, GoogleOptions},
        google_vertex::{self, GoogleVertexOptions},
        mistral_conversations::{self, MistralOptions},
        openai_codex_responses::{self, OpenAICodexResponsesOptions},
        openai_completions::{self, OpenAICompletionsOptions},
        openai_responses::{self, OpenAIResponsesOptions},
    },
    types::{
        AssistantMessageEvent, Model, SharedAssistantMessage, SimpleStreamOptions, StreamError,
        StreamOptions, TranscriptContext,
    },
    utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    api: String,
    model: Value,
    context: Value,
    #[serde(default)]
    options: Value,
    #[serde(default)]
    simple: bool,
    #[serde(default)]
    abort_before_request: bool,
    #[serde(default)]
    responses: Vec<RecordedResponse>,
}

#[derive(Deserialize)]
struct RecordedResponse {
    status: Option<u16>,
    headers: Option<HttpHeaders>,
    body: Option<String>,
    #[serde(rename = "bodyBase64")]
    body_base64: Option<String>,
    chunks: Option<Vec<String>>,
}

#[derive(Default, Serialize)]
struct Run {
    requests: Vec<HttpRequest>,
    events: Vec<AssistantMessageEvent>,
    result: Option<SharedAssistantMessage>,
    error: Option<StreamError>,
}

struct FakeFetch {
    responses: Vec<RecordedResponse>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl Fetch for FakeFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            let mut requests = self
                .requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let index = requests.len().min(self.responses.len().saturating_sub(1));
            let mut recorded = request.clone();
            if let Some(bytes) = &request.body_bytes {
                recorded.body = match serde_json::from_slice(bytes) {
                    Ok(body) => body,
                    Err(_)
                        if request
                            .headers
                            .get("content-encoding")
                            .is_some_and(|encoding| encoding == "zstd") =>
                    {
                        Value::Object(
                            bytes
                                .iter()
                                .enumerate()
                                .map(|(index, &byte)| (index.to_string(), Value::from(byte)))
                                .collect(),
                        )
                    }
                    Err(_) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
                };
            }
            requests.push(recorded);
            let response = self
                .responses
                .get(index)
                .ok_or_else(|| StreamError::new("No responses in scenario"))?;
            let status = response.status.unwrap_or(200);
            let headers = match &response.headers {
                Some(headers) => headers
                    .iter()
                    .map(|(name, value)| {
                        (
                            name.to_ascii_lowercase(),
                            value.trim_matches([' ', '\t', '\r', '\n']).to_owned(),
                        )
                    })
                    .collect(),
                None => HttpHeaders::from([("content-type".into(), "text/event-stream".into())]),
            };
            let body = (!matches!(status, 204 | 205 | 304))
                .then(|| {
                    if let Some(encoded) = &response.body_base64 {
                        return STANDARD
                            .decode(encoded)
                            .ok()
                            .map(|bytes| vec![Bytes::from(bytes)]);
                    }
                    response
                        .chunks
                        .clone()
                        .or_else(|| response.body.clone().map(|body| vec![body]))
                        .map(|chunks| chunks.into_iter().map(Bytes::from).collect())
                })
                .flatten()
                .map(|chunks: Vec<Bytes>| Box::pin(stream::iter(chunks.into_iter().map(Ok))) as _);
            Ok(HttpResponse {
                info: HttpResponseInfo { status, headers },
                body,
            })
        })
    }
}

async fn run_scenario(scenario: Scenario, run: &mut Run) -> Result<(), StreamError> {
    let json_error = |error: serde_json::Error| StreamError::new(error.to_string());
    let model = Arc::new(serde_json::from_value::<Model>(scenario.model).map_err(json_error)?);
    let context =
        serde_json::from_value::<TranscriptContext>(scenario.context).map_err(json_error)?;
    let options = if scenario.options.is_null() {
        serde_json::json!({})
    } else {
        scenario.options
    };
    let fetch = Arc::new(FakeFetch {
        responses: scenario.responses,
        requests: Mutex::default(),
    });

    let configure = |options: &mut StreamOptions| {
        options.fetch = Some(fetch.clone());
        if scenario.abort_before_request {
            let signal = CancellationToken::new();
            signal.cancel();
            options.signal = Some(signal);
        }
    };

    let mut events = if scenario.simple {
        let mut options =
            serde_json::from_value::<SimpleStreamOptions>(options).map_err(json_error)?;
        configure(&mut options.stream);
        let stream_simple = match scenario.api.as_str() {
            "anthropic-messages" => anthropic_messages::stream_simple,
            "azure-openai-responses" => azure_openai_responses::stream_simple,
            "bedrock-converse-stream" => bedrock_converse_stream::stream_simple,
            "openai-completions" => openai_completions::stream_simple,
            "openai-responses" => openai_responses::stream_simple,
            "openai-codex-responses" => openai_codex_responses::stream_simple,
            "google-generative-ai" => google_generative_ai::stream_simple,
            "google-vertex" => google_vertex::stream_simple,
            "mistral-conversations" => mistral_conversations::stream_simple,
            api => return Err(StreamError::new(format!("Unsupported API: {api}"))),
        };
        stream_simple(model, context, options)?
    } else {
        match scenario.api.as_str() {
            "anthropic-messages" => {
                let mut options =
                    serde_json::from_value::<AnthropicOptions>(options).map_err(json_error)?;
                configure(&mut options.stream);
                anthropic_messages::stream(model, context, options)
            }
            "azure-openai-responses" => {
                let mut options = serde_json::from_value::<AzureOpenAIResponsesOptions>(options)
                    .map_err(json_error)?;
                configure(&mut options.stream);
                azure_openai_responses::stream(model, context, options)
            }
            "bedrock-converse-stream" => {
                let mut options =
                    serde_json::from_value::<BedrockOptions>(options).map_err(json_error)?;
                configure(&mut options.stream);
                bedrock_converse_stream::stream(model, context, options)
            }
            "openai-completions" => {
                let mut options = serde_json::from_value::<OpenAICompletionsOptions>(options)
                    .map_err(json_error)?;
                configure(&mut options.stream);
                openai_completions::stream(model, context, options)
            }
            "openai-responses" => {
                let mut options = serde_json::from_value::<OpenAIResponsesOptions>(options)
                    .map_err(json_error)?;
                configure(&mut options.stream);
                openai_responses::stream(model, context, options)
            }
            "openai-codex-responses" => {
                let mut options = serde_json::from_value::<OpenAICodexResponsesOptions>(options)
                    .map_err(json_error)?;
                configure(&mut options.stream);
                openai_codex_responses::stream(model, context, options)
            }
            "google-generative-ai" => {
                let mut options =
                    serde_json::from_value::<GoogleOptions>(options).map_err(json_error)?;
                configure(&mut options.stream);
                google_generative_ai::stream(model, context, options)
            }
            "google-vertex" => {
                let mut options =
                    serde_json::from_value::<GoogleVertexOptions>(options).map_err(json_error)?;
                configure(&mut options.stream);
                google_vertex::stream(model, context, options)
            }
            "mistral-conversations" => {
                let mut options =
                    serde_json::from_value::<MistralOptions>(options).map_err(json_error)?;
                configure(&mut options.stream);
                mistral_conversations::stream(model, context, options)
            }
            api => return Err(StreamError::new(format!("Unsupported API: {api}"))),
        }
    };
    while let Some(event) = events.next().await {
        run.events.push(event);
    }
    let result = events.result().await;
    run.requests = std::mem::take(
        &mut *fetch
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    run.result = Some(result?);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut run = Run::default();
    let scenario = std::env::args_os()
        .nth(1)
        .ok_or_else(|| StreamError::new("Expected a scenario path"))
        .and_then(|path| {
            std::fs::read(PathBuf::from(path)).map_err(|error| StreamError::new(error.to_string()))
        })
        .and_then(|contents| {
            serde_json::from_slice(&contents).map_err(|error| StreamError::new(error.to_string()))
        });
    run.error = match scenario {
        Ok(scenario) => run_scenario(scenario, &mut run).await.err(),
        Err(error) => Some(error),
    };
    println!("{}", serde_json::to_string(&run)?);
    Ok(())
}
