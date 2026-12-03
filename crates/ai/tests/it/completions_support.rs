use std::sync::Arc;

use pixy_ai::{
    api::{
        anthropic_messages, openai_codex_responses,
        openai_completions::{self, OpenAICompletionsOptions},
        openai_responses,
    },
    types::{AssistantMessageEvent, Model, SimpleStreamOptions, StreamHooks, TranscriptContext},
    utils::http::HttpRequest,
};
use serde_json::{Value, json};

use crate::provider_support::{
    Capture, Reply, Script, collect, context, data_events, message, model, wire,
};

pub const HI: &str = "Hi";

pub fn completions_model(props: Value) -> Model {
    let mut base = json!({
        "id": "test-model",
        "name": "Test Model",
        "api": "openai-completions",
        "provider": "openai",
        "baseUrl": "https://api.openai.com/v1",
        "reasoning": false,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000,
        "maxTokens": 8192,
    });
    for (key, value) in props.as_object().expect("props") {
        base[key] = value.clone();
    }
    model(base)
}

pub fn local_model(props: Value) -> Model {
    let mut base = json!({
        "id": "local-model",
        "name": "Local",
        "provider": "local-vllm",
        "baseUrl": "http://localhost:8000/v1",
        "reasoning": true,
    });
    for (key, value) in props.as_object().expect("props") {
        base[key] = value.clone();
    }
    completions_model(base)
}

pub fn hello() -> TranscriptContext {
    context(
        vec![message(json!({"role": "user", "content": HI}))],
        vec![],
    )
}

pub fn stop_chunks() -> Vec<Value> {
    vec![
        json!({"id": "chatcmpl-test", "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": null}]}),
        json!({
            "id": "chatcmpl-test",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 1, "completion_tokens": 1,
                "prompt_tokens_details": {"cached_tokens": 0},
                "completion_tokens_details": {"reasoning_tokens": 0},
            },
        }),
    ]
}

pub fn sse(chunks: Vec<Value>) -> Reply {
    Reply::sse(format!("{}data: [DONE]\n\n", data_events(chunks)))
}

pub fn ok_script() -> Arc<Script> {
    Script::constant(|| sse(stop_chunks()))
}

pub struct Outcome {
    pub payload: Value,
    pub request: Option<HttpRequest>,
    pub requests: Vec<HttpRequest>,
    pub events: Vec<AssistantMessageEvent>,
    pub message: Value,
    pub provider_events: Vec<Value>,
}

impl Outcome {
    pub fn request(&self) -> &HttpRequest {
        self.request
            .as_ref()
            .expect("this run did not capture a request")
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.request().headers.get(name).map(String::as_str)
    }
}

pub fn simple_options(extra: Value) -> SimpleStreamOptions {
    let mut options: SimpleStreamOptions =
        serde_json::from_value(extra).expect("simple stream options");
    options.stream.api_key.get_or_insert_with(|| "test".into());
    options
}

pub async fn run_simple(
    model: &Model,
    context: TranscriptContext,
    extra: Value,
    script: Arc<Script>,
) -> Outcome {
    let capture = Arc::new(Capture::default());
    let mut options = simple_options(extra);
    options.stream.fetch = Some(script.clone());
    options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let model = Arc::new(model.clone());
    let stream = match model.api.as_str() {
        "anthropic-messages" => anthropic_messages::stream_simple(model, context, options),
        "openai-responses" => openai_responses::stream_simple(model, context, options),
        "openai-codex-responses" => openai_codex_responses::stream_simple(model, context, options),
        _ => openai_completions::stream_simple(model, context, options),
    }
    .expect("stream");
    finish(false, stream, script, capture).await
}

pub async fn run_responses(
    model: &Model,
    context: TranscriptContext,
    extra: Value,
    script: Arc<Script>,
) -> Outcome {
    responses(false, model, context, extra, script).await
}

pub async fn run_responses_allowing_rejection(
    model: &Model,
    context: TranscriptContext,
    extra: Value,
    script: Arc<Script>,
) -> Outcome {
    responses(true, model, context, extra, script).await
}

async fn responses(
    allow_rejected_before_sending: bool,
    model: &Model,
    context: TranscriptContext,
    extra: Value,
    script: Arc<Script>,
) -> Outcome {
    let capture = Arc::new(Capture::default());
    let mut options: openai_responses::OpenAIResponsesOptions =
        serde_json::from_value(extra).expect("responses options");
    options.stream.api_key.get_or_insert_with(|| "test".into());
    options.stream.fetch = Some(script.clone());
    options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let stream = openai_responses::stream(Arc::new(model.clone()), context, options);
    finish(allow_rejected_before_sending, stream, script, capture).await
}

pub fn responses_completed() -> Reply {
    let event = json!({
        "type": "response.completed",
        "sequence_number": 0,
        "response": {
            "id": "resp_xai_test",
            "status": "completed",
            "output": [],
            "usage": {
                "input_tokens": 1, "output_tokens": 1, "total_tokens": 2,
                "input_tokens_details": {"cached_tokens": 0},
            },
        },
    });
    Reply::sse(format!("data: {event}\n\ndata: [DONE]\n\n"))
}

pub async fn run_via_models(
    model: &Model,
    context: Value,
    extra: Value,
    env: &[(&str, &str)],
    script: Arc<Script>,
) -> Outcome {
    let capture = Arc::new(Capture::default());
    let values: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let models = Arc::new(pixy_ai::providers::all::builtin_models(
        pixy_ai::models::CreateModelsOptions {
            auth_context: Some(Arc::new(pixy_ai::auth::context::EnvContext::new(
                move |name: &str| {
                    values
                        .iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.clone())
                },
                None,
            ))),
            ..Default::default()
        },
    ));
    let mut options: SimpleStreamOptions = serde_json::from_value(extra).expect("options");
    options.stream.fetch = Some(script.clone());
    options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let stream = models.stream_simple(
        Arc::new(model.clone()),
        serde_json::from_value(context).expect("context"),
        options,
        Default::default(),
    );
    finish(false, stream, script, capture).await
}

pub async fn run_anthropic(
    model: &Model,
    context: TranscriptContext,
    extra: Value,
    script: Arc<Script>,
) -> Outcome {
    let capture = Arc::new(Capture::default());
    let mut options: anthropic_messages::AnthropicOptions =
        serde_json::from_value(extra).expect("anthropic options");
    options.stream.api_key.get_or_insert_with(|| "test".into());
    options.stream.fetch = Some(script.clone());
    options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let stream = anthropic_messages::stream(Arc::new(model.clone()), context, options);
    finish(false, stream, script, capture).await
}

pub async fn run_stream(
    model: &Model,
    context: TranscriptContext,
    extra: Value,
    script: Arc<Script>,
) -> Outcome {
    let capture = Arc::new(Capture::default());
    let mut options: OpenAICompletionsOptions =
        serde_json::from_value(extra).expect("completions options");
    options.stream.api_key.get_or_insert_with(|| "test".into());
    options.stream.fetch = Some(script.clone());
    options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let stream = openai_completions::stream(Arc::new(model.clone()), context, options);
    finish(false, stream, script, capture).await
}

async fn finish(
    allow_rejected_before_sending: bool,
    stream: pixy_ai::types::AssistantMessageEventStream,
    script: Arc<Script>,
    capture: Arc<Capture>,
) -> Outcome {
    let (events, result) = collect(stream).await;
    let requests = script.requests();
    let rejected_before_sending = allow_rejected_before_sending
        && wire(&result)["stopReason"] == "error"
        && requests.is_empty();
    assert!(
        rejected_before_sending || !requests.is_empty(),
        "no request was captured: {}",
        wire(&result)
    );
    let payload = capture
        .payloads
        .lock()
        .expect("payloads")
        .last()
        .cloned()
        .or_else(|| rejected_before_sending.then_some(Value::Null))
        .expect("payload hook did not run");
    let provider_events = capture.events.lock().expect("events").clone();
    Outcome {
        payload,
        request: requests.last().cloned(),
        requests,
        events,
        message: wire(&result),
        provider_events,
    }
}

pub fn builtin(provider: &str, id: &str) -> Model {
    let model = pixy_ai::providers::all::get_builtin_models(provider)
        .into_iter()
        .find(|model| model.id == id)
        .unwrap_or_else(|| panic!("missing model: {provider}/{id}"));
    (*model).clone()
}

pub fn builtin_ids(provider: &str) -> Vec<String> {
    pixy_ai::providers::all::get_builtin_models(provider)
        .into_iter()
        .map(|model| model.id.clone())
        .collect()
}

pub fn level_map(model: &Model) -> Value {
    serde_json::to_value(&model.thinking_level_map).expect("thinking level map")
}

pub fn levels(model: &Model) -> Vec<String> {
    pixy_ai::models::get_supported_thinking_levels(model)
        .into_iter()
        .map(|level| {
            serde_json::to_value(level)
                .expect("level")
                .as_str()
                .expect("level name")
                .to_owned()
        })
        .collect()
}

pub fn assert_subset(actual: &Value, expected: &Value, path: &str) {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, value) in expected {
                let found = actual
                    .get(key)
                    .unwrap_or_else(|| panic!("{path}.{key} is missing"));
                assert_subset(found, value, &format!("{path}.{key}"));
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            assert_eq!(actual.len(), expected.len(), "{path} length");
            for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                assert_subset(actual, expected, &format!("{path}[{index}]"));
            }
        }
        (Value::Number(actual), Value::Number(expected)) => {
            assert_eq!(actual.as_f64(), expected.as_f64(), "{path}");
        }
        _ => assert_eq!(actual, expected, "{path}"),
    }
}

pub fn model_value(model: &Model) -> Value {
    serde_json::to_value(model).expect("model value")
}
