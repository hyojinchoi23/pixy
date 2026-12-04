use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use futures::{FutureExt, StreamExt, channel::mpsc, future::BoxFuture};
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::{
    auth::types::{
        ApiKeyCredential, AuthContext, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        Credential,
    },
    models::{ModelsPersistence, ModelsPublication, PublishFn, RefreshModelsContext},
    models_store::ModelsStoreEntry,
    types::{
        AnyModel, ClassifierAnswer, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierQuestion, ImageContent, InputModality, StreamError, StreamOptions, ThinkingLevel,
    },
    utils::http::{Fetch, HttpBody, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
};
use pixy_core::{
    core::{
        auth_storage::{AuthStorage, AuthStorageContext},
        extensions::{
            CoreBindings, ExtensionFuture, ExtensionMode, ExtensionRunner, ExtensionUIContext,
            UiRequest, UiResponse,
        },
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        session_environment::SessionEnvironment,
    },
    extensions::llama::{
        LlamaExtensionOptions,
        client::{
            FetchSource, LlamaClient, LlamaModelInfo, LlamaProgress, normalize_llama_server_url,
        },
        create_llama_extension,
        huggingface::{
            HuggingFaceClient, HuggingFaceGate, HuggingFaceModel, HuggingFaceQuantization,
            find_hugging_face_token,
        },
        provider::{LLAMA_PROVIDER_ID, LlamaProviderController, create_llama_provider},
    },
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

type Requests = Arc<Mutex<Vec<(String, String, Value)>>>;

type Handler = dyn Fn(&Seen) -> Result<HttpResponse, StreamError> + Send + Sync;

struct Seen {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    raw: String,
    headers: HttpHeaders,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct FakeFetch {
    handler: Box<Handler>,
    requests: Requests,
}

impl Fetch for FakeFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            let url = url::Url::parse(&request.url).unwrap();
            let seen = Seen {
                method: request.method.clone(),
                path: url.path().to_owned(),
                query: url.query_pairs().into_owned().collect(),
                raw: format!(
                    "{}{}",
                    url.path(),
                    url.query()
                        .map(|query| format!("?{query}"))
                        .unwrap_or_default()
                ),
                headers: request.headers.clone(),
                body: request.body.clone(),
            };
            self.requests
                .lock()
                .push((seen.method.clone(), seen.raw.clone(), seen.body.clone()));
            (self.handler)(&seen)
        })
    }
}

fn fake(
    handler: impl Fn(&Seen) -> Result<HttpResponse, StreamError> + Send + Sync + 'static,
) -> (FetchSource, Requests) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let fetch: Arc<dyn Fetch> = Arc::new(FakeFetch {
        handler: Box::new(handler),
        requests: requests.clone(),
    });
    (FetchSource::new(Some(fetch)), requests)
}

fn respond(status: u16, value: &Value) -> Result<HttpResponse, StreamError> {
    let bytes = Bytes::from(value.to_string());
    let body: HttpBody = Box::pin(futures::stream::once(async move { Ok(bytes) }));
    Ok(HttpResponse {
        info: HttpResponseInfo {
            status,
            headers: HttpHeaders::new(),
        },
        body: Some(body),
    })
}

fn json_ok(value: Value) -> Result<HttpResponse, StreamError> {
    respond(200, &value)
}

fn not_found() -> Result<HttpResponse, StreamError> {
    respond(404, &Value::Null)
}

type Sender = mpsc::UnboundedSender<Result<Bytes, StreamError>>;

fn event_stream(senders: &Arc<Mutex<Vec<Sender>>>) -> Result<HttpResponse, StreamError> {
    let (sender, receiver) = mpsc::unbounded();
    senders.lock().push(sender);
    let body: HttpBody = Box::pin(receiver.map(|chunk| chunk));
    Ok(HttpResponse {
        info: HttpResponseInfo {
            status: 200,
            headers: HttpHeaders::new(),
        },
        body: Some(body),
    })
}

fn send_event(senders: &Arc<Mutex<Vec<Sender>>>, event: &Value) {
    for sender in senders.lock().iter() {
        let _ = sender.unbounded_send(Ok(Bytes::from(format!("data: {event}\n\n"))));
    }
}

const URL: &str = "http://127.0.0.1:9931";

fn make_controller(fetch: FetchSource) -> LlamaProviderController {
    create_llama_provider(fetch, Arc::new(|_| None))
}

fn catalog(entries: Value) -> Vec<LlamaModelInfo> {
    serde_json::from_value(entries).unwrap()
}

fn credential(url: &str) -> Credential {
    Credential::ApiKey(ApiKeyCredential {
        key: Some("local".into()),
        env: Some(IndexMap::from([(
            "LLAMA_BASE_URL".to_owned(),
            url.to_owned(),
        )])),
    })
}

fn refresh_context(
    credential: &Credential,
    stored: Option<ModelsStoreEntry>,
    allow_network: bool,
    cache: &Arc<Mutex<Option<ModelsStoreEntry>>>,
) -> RefreshModelsContext {
    let cache = cache.clone();
    let publisher: PublishFn = Arc::new(move |publication: ModelsPublication| {
        let cache = cache.clone();
        async move {
            match publication.persist {
                ModelsPersistence::Keep => {}
                ModelsPersistence::Delete => *cache.lock() = None,
                ModelsPersistence::Write(entry) => *cache.lock() = Some(entry),
            }
            if let Some(update) = publication.update {
                update();
            }
            Ok(true)
        }
        .boxed()
    });
    let mut context = RefreshModelsContext::new(CancellationToken::new(), publisher);
    context.credential = Some(credential.clone());
    context.stored = stored;
    context.allow_network = allow_network;
    context
}

fn ids(controller: &LlamaProviderController) -> Vec<String> {
    controller
        .get_models()
        .iter()
        .map(|model| model.id.clone())
        .collect()
}

fn classifier_pairs(controller: &LlamaProviderController) -> Vec<(String, String)> {
    controller
        .get_classifiers()
        .iter()
        .map(|model| (model.id.clone(), model.api.clone()))
        .collect()
}

fn stored_pairs(entry: &Option<ModelsStoreEntry>) -> Vec<(String, String, String)> {
    entry
        .as_ref()
        .unwrap()
        .models
        .iter()
        .map(|model| {
            let field = |name: &str| model[name].as_str().unwrap().to_owned();
            (field("id"), field("api"), field("baseUrl"))
        })
        .collect()
}

fn pair(id: &str, api: &str) -> (String, String) {
    (id.to_owned(), api.to_owned())
}

#[tokio::test]
async fn registers_a_native_provider_and_llama_command() {
    let runner = ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None));
    runner
        .register_extension(
            "builtin:llama.cpp",
            create_llama_extension(Default::default()),
        )
        .unwrap();
    let runtime = ModelRuntime::create(
        &SessionEnvironment::new("/work", "/home", |_| None),
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let runtime = Arc::new(Mutex::new(runtime));
    runner
        .bind_core(CoreBindings {
            model_runtime: Some(runtime.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let command = runner.get_command("llama").unwrap();
    assert_eq!(
        command.command.options.description.as_deref(),
        Some("Manage llama.cpp router models")
    );
    assert_eq!(
        runtime
            .lock()
            .get_registered_provider_ids()
            .collect::<Vec<_>>(),
        [LLAMA_PROVIDER_ID]
    );
}

#[test]
fn normalizes_management_and_inference_urls() {
    assert_eq!(
        normalize_llama_server_url("http://127.0.0.1:9931/v1/").unwrap(),
        "http://127.0.0.1:9931"
    );
    assert_eq!(
        normalize_llama_server_url("https://example.com/prefix/v1").unwrap(),
        "https://example.com/prefix"
    );
    assert!(
        normalize_llama_server_url("file:///tmp/llama")
            .unwrap_err()
            .to_string()
            .contains("http or https")
    );
}

#[tokio::test]
async fn names_the_server_and_the_cause_when_it_cannot_be_reached() {
    let (fetch, _) = fake(|_| {
        #[derive(Debug, thiserror::Error)]
        #[error("transport failed")]
        struct TransportFailure(#[source] std::io::Error);

        let error = StreamError::from_connection_cause(
            TransportFailure(std::io::Error::other("connect ECONNREFUSED 127.0.0.1:9")),
            1,
        );
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            r#"{"name":"APIConnectionError","message":"Connection error.: connect ECONNREFUSED 127.0.0.1:9"}"#
        );
        Err(error)
    });
    let error = LlamaClient::new("http://127.0.0.1:9", None, fetch)
        .unwrap()
        .list(None)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Could not reach llama.cpp server at http://127.0.0.1:9: connect ECONNREFUSED 127.0.0.1:9"
    );
    let source = std::error::Error::source(&error)
        .unwrap()
        .downcast_ref::<StreamError>()
        .unwrap();
    assert_eq!(
        source.connection_detail(),
        "connect ECONNREFUSED 127.0.0.1:9"
    );
    assert!(std::error::Error::source(source).is_none());
}

#[test]
fn exposes_loaded_and_sleeping_models_with_router_metadata() {
    let controller = make_controller(FetchSource::default());
    controller
        .set_catalog(
            &catalog(json!([
                {
                    "id": "loaded",
                    "status": {"value": "loaded", "args": ["llama-server", "--n-gpu-layers", "999"]},
                    "architecture": {"input_modalities": ["text", "image"]},
                    "meta": {"n_ctx": 65536, "n_ctx_train": 131072}
                },
                {"id": "sleeping", "status": {"value": "sleeping"}},
                {"id": "unloaded", "status": {"value": "unloaded"}},
                {"id": "loading", "status": {"value": "loading"}}
            ])),
            "http://localhost:9931",
            false,
        )
        .unwrap();
    let models = controller.get_models();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "loaded");
    assert_eq!(models[0].base_url, "http://localhost:9931/v1");
    assert_eq!(models[0].context_window, 65536);
    assert_eq!(models[0].max_tokens, 65536);
    assert_eq!(models[0].input, [InputModality::Text, InputModality::Image]);
    assert_eq!(models[1].id, "sleeping");
    assert_eq!(models[1].base_url, "http://localhost:9931/v1");
}

#[test]
fn uses_the_trained_context_length_the_router_reports_for_unloaded_models() {
    let controller = make_controller(FetchSource::default());
    controller
        .set_catalog(
            &catalog(json!([
                {"id": "trained", "status": {"value": "unloaded"}, "source": "preset", "context_length": 32768},
                {
                    "id": "configured",
                    "status": {"value": "unloaded", "args": ["llama-server", "--ctx-size", "16384"]},
                    "source": "preset",
                    "context_length": 32768
                },
                {"id": "unknown", "status": {"value": "unloaded"}, "source": "preset"}
            ])),
            "http://localhost:9931",
            true,
        )
        .unwrap();
    let windows: Vec<(String, i64)> = controller
        .get_models()
        .iter()
        .map(|model| (model.id.clone(), model.context_window))
        .collect();
    assert_eq!(
        windows,
        [
            ("trained".to_owned(), 32768),
            ("configured".to_owned(), 16384),
            ("unknown".to_owned(), 128000)
        ]
    );
}

#[tokio::test]
async fn discovers_chat_template_thinking_support_for_loaded_models() {
    let props_requests = Arc::new(Mutex::new(0));
    let counter = props_requests.clone();
    let (fetch, _) = fake(move |seen| match seen.path.as_str() {
        "/models" => json_ok(
            json!({"data": [{"id": "qwen", "status": {"value": "loaded"}, "meta": {"n_ctx": 32768}}]}),
        ),
        "/props" => {
            *counter.lock() += 1;
            assert_eq!(seen.query.get("model").map(String::as_str), Some("qwen"));
            assert_eq!(
                seen.query.get("autoload").map(String::as_str),
                Some("false")
            );
            json_ok(json!({"chat_template": "{% if enable_thinking %}think{% endif %}"}))
        }
        _ => not_found(),
    });
    let controller = make_controller(fetch);
    let cache = Arc::new(Mutex::new(None));
    controller
        .refresh_models(&refresh_context(&credential(URL), None, true, &cache))
        .await
        .unwrap();
    assert_eq!(*props_requests.lock(), 1);
    let models = controller.get_models();
    assert_eq!(models.len(), 1);
    let model = &models[0];
    assert_eq!(model.id, "qwen");
    assert!(model.reasoning);
    assert_eq!(
        model.thinking_level_map,
        IndexMap::from([
            (ThinkingLevel::Off, Some("off".to_owned())),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, Some("medium".to_owned())),
            (ThinkingLevel::High, None),
            (ThinkingLevel::Xhigh, None),
        ])
    );
    assert_eq!(
        model.compat.as_ref().unwrap().thinking_format.as_deref(),
        Some("qwen-chat-template")
    );
}

#[tokio::test]
async fn persists_and_restores_selectable_models_for_cache_only_startup_refreshes() {
    let (fetch, _) = fake(|seen| match seen.raw.as_str() {
        "/models" => json_ok(json!({"data": [
            {"id": "loaded", "status": {"value": "loaded"}, "meta": {"n_ctx": 32768}},
            {"id": "sleeping", "status": {"value": "sleeping"}, "meta": {"n_ctx": 32768}},
            {"id": "unloaded", "status": {"value": "unloaded"}}
        ]})),
        "/props?model=loaded&autoload=false" => json_ok(json!({})),
        _ => not_found(),
    });
    let cache = Arc::new(Mutex::new(None));
    let first = make_controller(fetch.clone());
    first
        .refresh_models(&refresh_context(&credential(URL), None, true, &cache))
        .await
        .unwrap();
    assert_eq!(ids(&first), ["loaded", "sleeping"]);
    let stored = cache.lock().clone();
    assert_eq!(
        stored_pairs(&stored)
            .into_iter()
            .map(|(id, api, _)| (id, api))
            .collect::<Vec<_>>(),
        [
            pair("loaded", "openai-completions"),
            pair("sleeping", "openai-completions"),
            pair("loaded", "llama-cpp-classify"),
            pair("sleeping", "llama-cpp-classify"),
        ]
    );

    let second = make_controller(fetch);
    second
        .refresh_models(&refresh_context(&credential(URL), stored, false, &cache))
        .await
        .unwrap();
    let models = second.get_models();
    assert_eq!(models.len(), 2);
    for (model, id) in models.iter().zip(["loaded", "sleeping"]) {
        assert_eq!(model.id, id);
        assert_eq!(model.base_url, format!("{URL}/v1"));
        assert_eq!(model.context_window, 32768);
    }
    let classifiers = second.get_classifiers();
    assert_eq!(classifiers.len(), 2);
    for (model, id) in classifiers.iter().zip(["loaded", "sleeping"]) {
        assert_eq!(model.id, id);
        assert_eq!(model.api, "llama-cpp-classify");
        assert_eq!(model.base_url, URL);
        assert_eq!(model.context_window, 32768);
    }
}

#[tokio::test]
async fn preserves_cached_llama_cpp_context_for_unloaded_autoload_presets() {
    let loaded = Arc::new(Mutex::new(true));
    let unloaded_args: Arc<Mutex<Option<Vec<&'static str>>>> = Arc::new(Mutex::new(None));
    let (loaded_flag, args_flag) = (loaded.clone(), unloaded_args.clone());
    let (fetch, _) = fake(move |seen| match seen.raw.as_str() {
        "/models" => {
            if *loaded_flag.lock() {
                json_ok(json!({"data": [{
                    "id": "qwen", "status": {"value": "loaded"}, "source": "preset",
                    "meta": {"n_ctx": 65536, "n_ctx_train": 128000}
                }]}))
            } else {
                let mut status = json!({"value": "unloaded"});
                if let Some(args) = args_flag.lock().as_ref() {
                    status["args"] = json!(args);
                }
                json_ok(json!({"data": [{
                    "id": "qwen", "status": status, "source": "preset", "context_length": 128000
                }]}))
            }
        }
        "/props?model=qwen&autoload=false" => json_ok(json!({})),
        "/props" => json_ok(json!({"role": "router", "models_autoload": true})),
        _ => not_found(),
    });
    let cache = Arc::new(Mutex::new(None));
    let stored_windows = |cache: &Arc<Mutex<Option<ModelsStoreEntry>>>| -> Vec<i64> {
        cache
            .lock()
            .as_ref()
            .unwrap()
            .models
            .iter()
            .map(|model| model["contextWindow"].as_i64().unwrap())
            .collect()
    };
    let first = make_controller(fetch.clone());
    first
        .refresh_models(&refresh_context(&credential(URL), None, true, &cache))
        .await
        .unwrap();
    assert_eq!(stored_windows(&cache), [65536, 65536]);

    *loaded.lock() = false;
    let second = make_controller(fetch);
    let stored = cache.lock().clone();
    second
        .refresh_models(&refresh_context(&credential(URL), stored, true, &cache))
        .await
        .unwrap();
    let models = second.get_models();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "qwen");
    assert_eq!(models[0].context_window, 65536);
    assert_eq!(stored_windows(&cache), [65536, 65536]);

    *unloaded_args.lock() = Some(vec!["llama-server", "--ctx-size", "32768"]);
    let stored = cache.lock().clone();
    second
        .refresh_models(&refresh_context(&credential(URL), stored, true, &cache))
        .await
        .unwrap();
    assert_eq!(stored_windows(&cache), [32768, 32768]);
}

#[tokio::test]
async fn exposes_unloaded_models_when_router_autoload_is_enabled() {
    let props_requests = Arc::new(Mutex::new(0));
    let counter = props_requests.clone();
    let (fetch, _) = fake(move |seen| {
        assert_eq!(seen.header("authorization"), Some("Bearer local"));
        match seen.raw.as_str() {
            "/models" => json_ok(json!({"data": [
                {"id": "preset", "status": {"value": "unloaded"}, "source": "preset", "meta": {"n_ctx": 65536}},
                {"id": "failed-preset", "status": {"value": "unloaded", "failed": true}, "source": "preset"},
                {"id": "cache", "status": {"value": "unloaded"}, "source": "cache"},
                {"id": "models-dir", "status": {"value": "unloaded"}, "source": "models_dir"}
            ]})),
            "/props" => {
                *counter.lock() += 1;
                json_ok(json!({"role": "router", "models_autoload": true}))
            }
            _ => not_found(),
        }
    });
    let controller = make_controller(fetch);
    let cache = Arc::new(Mutex::new(None));
    controller
        .refresh_models(&refresh_context(&credential(URL), None, true, &cache))
        .await
        .unwrap();
    assert_eq!(*props_requests.lock(), 1);
    assert_eq!(ids(&controller), ["preset", "cache", "models-dir"]);
    let stored = cache.lock().clone();
    assert_eq!(
        stored_pairs(&stored)
            .into_iter()
            .map(|(id, api, _)| (id, api))
            .collect::<Vec<_>>(),
        [
            pair("preset", "openai-completions"),
            pair("cache", "openai-completions"),
            pair("models-dir", "openai-completions"),
            pair("preset", "llama-cpp-classify"),
            pair("cache", "llama-cpp-classify"),
            pair("models-dir", "llama-cpp-classify"),
        ]
    );
}

fn classifier_options(fetch: &FetchSource) -> ClassifierOptions {
    ClassifierOptions {
        stream: StreamOptions {
            api_key: Some("local".into()),
            fetch: Some(fetch.get().unwrap()),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn find_classifier(controller: &LlamaProviderController, id: &str) -> Arc<ClassifierModel> {
    controller
        .get_classifiers()
        .into_iter()
        .find(|model| model.id == id)
        .unwrap()
}

#[tokio::test]
async fn classifies_with_selectable_models_through_llama_server() {
    let (fetch, requests) = fake(|seen| {
        assert_eq!(seen.body["model"], "qwen");
        match seen.path.as_str() {
            "/tokenize" => {
                let content = seen.body["content"].as_str().unwrap_or("");
                let tokens: Vec<u32> = content.chars().map(u32::from).collect();
                json_ok(json!({"tokens": tokens}))
            }
            "/apply-template" => json_ok(json!({"prompt": "<|im_start|>assistant\n"})),
            "/completion" => json_ok(json!({"completion_probabilities": [{"top_logprobs": [
                {"id": 66, "token": "B", "logprob": -0.1},
                {"id": 65, "token": "A", "logprob": -2.4}
            ]}]})),
            _ => not_found(),
        }
    });
    let controller = make_controller(fetch.clone());
    controller
        .set_catalog(
            &catalog(json!([{"id": "qwen", "status": {"value": "loaded"}}])),
            URL,
            false,
        )
        .unwrap();
    let classifier = find_classifier(&controller, "qwen");
    let mut model = (*classifier).clone();
    model.base_url = format!("{URL}/v1");
    let result = controller
        .provider()
        .classifier
        .unwrap()
        .classify(
            Arc::new(model),
            ClassifierContext {
                state: json!({"message": "The build is red again."})
                    .as_object()
                    .unwrap()
                    .clone(),
                images: None,
                questions: IndexMap::from([(
                    "kind".to_owned(),
                    ClassifierQuestion::Choice {
                        instructions: "What is this about?".into(),
                        criteria: IndexMap::from([
                            ("billing".to_owned(), String::new()),
                            ("ci".to_owned(), String::new()),
                        ]),
                    },
                )]),
            },
            classifier_options(&fetch),
        )
        .await;
    assert_eq!(result.error_message, None);
    assert!(matches!(
        result.answers.get("kind"),
        Some(ClassifierAnswer::Choice { choice, .. }) if choice == "ci"
    ));
    assert!(
        requests
            .lock()
            .iter()
            .any(|(_, path, _)| path == "/completion")
    );
}

#[tokio::test]
async fn exposes_decision_models_reported_by_the_catalog_as_native_system_one_classifiers() {
    let props_models = Arc::new(Mutex::new(Vec::<String>::new()));
    let system_one = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (props_seen, system_seen) = (props_models.clone(), system_one.clone());
    let (fetch, _) = fake(move |seen| match seen.path.as_str() {
        "/models" => json_ok(json!({"data": [
            {"id": "qwen", "status": {"value": "loaded"},
             "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]}, "meta": {"n_ctx": 32768}},
            {"id": "kev", "status": {"value": "loaded"},
             "architecture": {"input_modalities": ["text"], "output_modalities": ["decisions"]}, "meta": {"n_ctx": 8192}},
            {"id": "laya", "status": {"value": "sleeping"},
             "architecture": {"input_modalities": ["text"], "output_modalities": ["decisions"]}},
            {"id": "legacy", "status": {"value": "loaded"}}
        ]})),
        "/props" => {
            props_seen
                .lock()
                .push(seen.query.get("model").cloned().unwrap_or_default());
            json_ok(json!({}))
        }
        "/v1/systemone" => {
            system_seen.lock().push(seen.body.clone());
            let answers: serde_json::Map<String, Value> = seen.body["questions"]
                .as_object()
                .unwrap()
                .keys()
                .map(|id| (id.clone(), json!({"type": "noul", "noul": 0.82})))
                .collect();
            json_ok(json!({
                "model": seen.body["model"],
                "answers": answers,
                "usage": {"input_tokens": 42, "output_tokens": 0}
            }))
        }
        _ => not_found(),
    });
    let cache = Arc::new(Mutex::new(None));
    let controller = make_controller(fetch.clone());
    controller
        .refresh_models(&refresh_context(&credential(URL), None, true, &cache))
        .await
        .unwrap();

    assert!(system_one.lock().is_empty());
    let mut props = props_models.lock().clone();
    props.sort();
    assert_eq!(props, ["legacy", "qwen"]);
    assert_eq!(ids(&controller), ["qwen", "legacy"]);
    let stored = cache.lock().clone();
    assert_eq!(
        stored_pairs(&stored),
        [
            (
                "qwen".to_owned(),
                "openai-completions".to_owned(),
                format!("{URL}/v1")
            ),
            (
                "legacy".to_owned(),
                "openai-completions".to_owned(),
                format!("{URL}/v1")
            ),
            (
                "qwen".to_owned(),
                "llama-cpp-classify".to_owned(),
                URL.to_owned()
            ),
            (
                "kev".to_owned(),
                "typesafe-system-one".to_owned(),
                format!("{URL}/v1")
            ),
            (
                "laya".to_owned(),
                "typesafe-system-one".to_owned(),
                format!("{URL}/v1")
            ),
            (
                "legacy".to_owned(),
                "llama-cpp-classify".to_owned(),
                URL.to_owned()
            ),
        ]
    );

    let kev = find_classifier(&controller, "kev");
    assert_eq!(kev.context_window, 8192);
    let result = controller
        .provider()
        .classifier
        .unwrap()
        .classify(
            kev,
            ClassifierContext {
                state: json!({"message": "I was charged twice."})
                    .as_object()
                    .unwrap()
                    .clone(),
                images: None,
                questions: IndexMap::from([(
                    "angry".to_owned(),
                    serde_json::from_value(json!({
                        "type": "bool",
                        "instructions": "Is the customer angry?",
                        "criteria": {"true": "angry", "false": "calm"}
                    }))
                    .unwrap(),
                )]),
            },
            classifier_options(&fetch),
        )
        .await;
    assert_eq!(result.error_message, None);
    assert!(matches!(
        result.answers.get("angry"),
        Some(ClassifierAnswer::Bool { probability }) if (*probability - 0.82).abs() < 1e-9
    ));
    let usage = result.usage.unwrap();
    assert_eq!((usage.input, usage.output), (42, 0));
    assert_eq!(
        *system_one.lock(),
        [json!({
            "model": "kev",
            "state": {"message": "I was charged twice."},
            "questions": {"angry": {
                "type": "noul",
                "instructions": "Is the customer angry?",
                "criteria": {"true": "angry", "false": "calm"}
            }}
        })]
    );

    let restored = make_controller(fetch);
    restored
        .refresh_models(&refresh_context(&credential(URL), stored, false, &cache))
        .await
        .unwrap();
    assert_eq!(ids(&restored), ["qwen", "legacy"]);
    assert_eq!(
        classifier_pairs(&restored),
        [
            pair("qwen", "llama-cpp-classify"),
            pair("kev", "typesafe-system-one"),
            pair("laya", "typesafe-system-one"),
            pair("legacy", "llama-cpp-classify"),
        ]
    );
}

#[tokio::test]
async fn sends_images_to_decision_models_that_advertise_image_input_as_data_urls() {
    let seen_requests = Arc::new(Mutex::new(Vec::<(HttpHeaders, Value)>::new()));
    let sink = seen_requests.clone();
    let (fetch, _) = fake(move |seen| {
        sink.lock().push((seen.headers.clone(), seen.body.clone()));
        json_ok(json!({"answers": {"screenshot": {"type": "noul", "noul": 0.9}}}))
    });
    let controller = make_controller(fetch.clone());
    controller
        .set_catalog(
            &catalog(json!([
                {"id": "clef", "status": {"value": "loaded"},
                 "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["decisions"]}},
                {"id": "vision-chat", "status": {"value": "loaded"},
                 "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["text"]}}
            ])),
            URL,
            false,
        )
        .unwrap();
    let inputs: Vec<(String, Vec<InputModality>)> = controller
        .get_classifiers()
        .iter()
        .map(|model| (model.id.clone(), model.input.clone()))
        .collect();
    assert_eq!(
        inputs,
        [
            (
                "clef".to_owned(),
                vec![InputModality::Text, InputModality::Image]
            ),
            ("vision-chat".to_owned(), vec![InputModality::Text]),
        ]
    );
    let result = controller
        .provider()
        .classifier
        .unwrap()
        .classify(
            find_classifier(&controller, "clef"),
            ClassifierContext {
                state: json!({"task": "Check the screenshot."})
                    .as_object()
                    .unwrap()
                    .clone(),
                images: Some(vec![ImageContent {
                    mime_type: "image/png".into(),
                    data: "iVBORw0KGgo=".into(),
                }]),
                questions: IndexMap::from([(
                    "screenshot".to_owned(),
                    serde_json::from_value(json!({
                        "type": "bool",
                        "instructions": "Is this a screenshot?",
                        "criteria": {"true": "", "false": ""}
                    }))
                    .unwrap(),
                )]),
            },
            classifier_options(&fetch),
        )
        .await;
    assert_eq!(result.error_message, None);
    assert!(matches!(
        result.answers.get("screenshot"),
        Some(ClassifierAnswer::Bool { probability }) if (*probability - 0.9).abs() < 1e-9
    ));
    let requests = seen_requests.lock();
    assert_eq!(requests.len(), 1);
    let (headers, body) = &requests[0];
    assert!(
        headers
            .keys()
            .all(|name| !name.eq_ignore_ascii_case("typesafe-danger-zone-images"))
    );
    assert_eq!(body["model"], "clef");
    assert_eq!(body["state"], json!({"task": "Check the screenshot."}));
    assert_eq!(
        body["images"],
        json!(["data:image/png;base64,iVBORw0KGgo="])
    );
    assert!(body.get("assets").is_none());
}

#[test]
fn lists_decision_models_that_also_output_text_for_chat() {
    let controller = make_controller(FetchSource::default());
    controller
        .set_catalog(
            &catalog(json!([
                {"id": "decide", "status": {"value": "sleeping"}, "architecture": {"output_modalities": ["decisions"]}},
                {"id": "hybrid", "status": {"value": "loaded"}, "architecture": {"output_modalities": ["text", "decisions"]}}
            ])),
            "http://localhost:9931",
            false,
        )
        .unwrap();
    assert_eq!(ids(&controller), ["hybrid"]);
    assert_eq!(
        classifier_pairs(&controller),
        [
            pair("decide", "typesafe-system-one"),
            pair("hybrid", "typesafe-system-one"),
        ]
    );
    assert_eq!(
        controller
            .get_all_models()
            .iter()
            .filter(|model| matches!(model, AnyModel::Classifier(_)))
            .count(),
        2
    );
}

#[tokio::test]
async fn hides_unloaded_presets_when_router_autoload_is_disabled() {
    let (fetch, _) = fake(|seen| match seen.raw.as_str() {
        "/models" => json_ok(
            json!({"data": [{"id": "preset", "status": {"value": "unloaded"}, "source": "preset"}]}),
        ),
        "/props" => json_ok(json!({"role": "router", "models_autoload": false})),
        _ => not_found(),
    });
    let controller = make_controller(fetch);
    let cache = Arc::new(Mutex::new(None));
    controller
        .refresh_models(&refresh_context(&credential(URL), None, true, &cache))
        .await
        .unwrap();
    assert!(controller.get_models().is_empty());
}

struct EmptyContext;

impl AuthContext for EmptyContext {}

struct Answers(Mutex<Vec<String>>);

impl AuthInteraction for Answers {
    fn prompt(&self, _prompt: AuthPrompt, _signal: CancellationToken) -> AuthFuture<'_, String> {
        Box::pin(async move { Ok(self.0.lock().remove(0)) })
    }

    fn notify(&self, _event: AuthEvent) {}
}

#[tokio::test]
async fn stays_dormant_until_configured_and_stores_url_plus_optional_key() {
    let (fetch, _) = fake(|seen| {
        assert_eq!(seen.header("authorization"), Some("Bearer secret"));
        json_ok(json!({"data": []}))
    });
    let provider = make_controller(fetch).provider();
    let auth = provider.auth.api_key.clone().unwrap();
    let signal = CancellationToken::new();
    assert!(
        auth.check(&EmptyContext, None, &signal)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.resolve(&EmptyContext, None, &signal)
            .await
            .unwrap()
            .is_none()
    );

    let interaction = Answers(Mutex::new(vec![URL.to_owned(), "secret".to_owned()]));
    let credential = auth.login(&interaction, &signal).await.unwrap();
    assert_eq!(credential.key.as_deref(), Some("secret"));
    assert_eq!(
        credential.env,
        Some(IndexMap::from([(
            "LLAMA_BASE_URL".to_owned(),
            URL.to_owned()
        )]))
    );
    let resolved = auth
        .resolve(&EmptyContext, Some(&credential), &signal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved.auth.api_key.as_deref(), Some("secret"));
    assert_eq!(
        resolved.auth.base_url.as_deref(),
        Some(&*format!("{URL}/v1"))
    );
    assert_eq!(
        resolved.env,
        Some(IndexMap::from([(
            "LLAMA_BASE_URL".to_owned(),
            URL.to_owned()
        )]))
    );
    assert_eq!(resolved.source.as_deref(), Some("stored credential"));
}

#[tokio::test]
async fn searches_hugging_face_and_reads_quantizations_plus_access_requirements() {
    let (fetch, _) = fake(|seen| {
        assert_eq!(seen.header("authorization"), Some("Bearer hf-secret"));
        if seen.path == "/api/models" {
            assert_eq!(
                seen.query.get("search").map(String::as_str),
                Some("qwen coder")
            );
            assert_eq!(seen.query.get("filter").map(String::as_str), Some("gguf"));
            assert_eq!(
                seen.query.get("sort").map(String::as_str),
                Some("downloads")
            );
            return json_ok(json!([{"id": "owner/model-GGUF", "downloads": 1200}]));
        }
        if seen.raw == "/api/models/owner/model-GGUF?blobs=true" {
            return json_ok(json!({
                "id": "owner/model-GGUF",
                "gated": "manual",
                "siblings": [
                    {"rfilename": "model-Q5_K_M.gguf", "size": 6000},
                    {"rfilename": "model-Q4_K_M-00001-of-00002.gguf", "size": 2000},
                    {"rfilename": "model-Q4_K_M-00002-of-00002.gguf", "size": 3000},
                    {"rfilename": "mmproj-F16.gguf", "size": 1000}
                ]
            }));
        }
        not_found()
    });
    let client = HuggingFaceClient::new(Some("hf-secret".into()), None, fetch);
    assert_eq!(
        client.search("qwen coder", None).await.unwrap(),
        [HuggingFaceModel {
            id: "owner/model-GGUF".into(),
            downloads: 1200.0
        }]
    );
    let details = client.details("owner/model-GGUF", None).await.unwrap();
    assert_eq!(details.id, "owner/model-GGUF");
    assert_eq!(details.gated, Some(HuggingFaceGate::Manual));
    assert_eq!(
        details.quantizations,
        [
            HuggingFaceQuantization {
                name: "Q4_K_M".into(),
                size: Some(5000.0)
            },
            HuggingFaceQuantization {
                name: "Q5_K_M".into(),
                size: Some(6000.0)
            },
        ]
    );
    let token = find_hugging_face_token(
        &|name| (name == "HF_TOKEN").then(|| " hf-secret ".to_owned()),
        std::path::Path::new("/nonexistent"),
        std::path::Path::new("/nonexistent"),
    )
    .await;
    assert_eq!(token.as_deref(), Some("hf-secret"));
}

#[tokio::test]
async fn loads_with_sse_progress_and_waits_for_the_loaded_catalog_state() {
    let status = Arc::new(Mutex::new("unloaded"));
    let senders: Arc<Mutex<Vec<Sender>>> = Arc::default();
    let (state, streams) = (status.clone(), senders.clone());
    let (fetch, _) = fake(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            (_, "/models/sse") => event_stream(&streams),
            ("POST", "/models/load") => {
                *state.lock() = "loading";
                let (state, streams) = (state.clone(), streams.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    send_event(
                        &streams,
                        &json!({
                            "model": "test-model",
                            "event": "status_change",
                            "data": {
                                "status": "loading",
                                "progress": {"stages": ["text_model", "mmproj_model"], "current": "text_model", "value": 0.5}
                            }
                        }),
                    );
                    *state.lock() = "loaded";
                    send_event(
                        &streams,
                        &json!({
                            "model": "test-model", "event": "status_change", "data": {"status": "loaded"}
                        }),
                    );
                });
                json_ok(json!({"success": true}))
            }
            (_, "/models") => {
                json_ok(json!({"data": [{"id": "test-model", "status": {"value": *state.lock()}}]}))
            }
            _ => not_found(),
        },
    );
    let progress = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = progress.clone();
    let model = LlamaClient::new(URL, None, fetch)
        .unwrap()
        .load_and_wait(
            "test-model",
            Arc::new(move |entry: LlamaProgress| sink.lock().push(entry.message)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(model.status.value, "loaded");
    assert!(progress.lock().contains(&"Loading text model".to_owned()));
    assert_eq!(status.lock().to_string(), "loaded");
}

#[tokio::test]
async fn downloads_with_byte_progress_and_returns_the_refreshed_catalog() {
    let status = Arc::new(Mutex::new("missing"));
    let senders: Arc<Mutex<Vec<Sender>>> = Arc::default();
    let (state, streams) = (status.clone(), senders.clone());
    let (fetch, _) = fake(move |seen| {
        if seen.path == "/models/sse" {
            return event_stream(&streams);
        }
        if seen.method == "POST" && seen.path == "/models" {
            *state.lock() = "downloading";
            let (state, streams) = (state.clone(), streams.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                send_event(
                    &streams,
                    &json!({
                        "model": "owner/repo:Q4_K_M",
                        "event": "download_progress",
                        "data": {"progress": {"https://example/model.gguf": {"done": 512, "total": 1024}}}
                    }),
                );
                *state.lock() = "unloaded";
                send_event(
                    &streams,
                    &json!({
                        "model": "owner/repo:Q4_K_M", "event": "download_finished", "data": {}
                    }),
                );
            });
            return json_ok(json!({"success": true}));
        }
        if seen.path == "/models" {
            let current = *state.lock();
            let data = if current == "missing" {
                json!([])
            } else {
                json!([{"id": "owner/repo:Q4_K_M", "status": {"value": current}}])
            };
            return json_ok(json!({"data": data}));
        }
        not_found()
    });
    let progress = Arc::new(Mutex::new(Vec::<LlamaProgress>::new()));
    let sink = progress.clone();
    let models = LlamaClient::new(URL, None, fetch)
        .unwrap()
        .download_and_wait(
            "owner/repo:Q4_K_M",
            Arc::new(move |entry| sink.lock().push(entry)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        models,
        [LlamaModelInfo::new("owner/repo:Q4_K_M", "unloaded")]
    );
    assert!(progress.lock().contains(&LlamaProgress {
        message: "Downloading model".into(),
        ratio: Some(0.5),
        detail: Some("512 B / 1.00 KiB".into()),
    }));
}

#[tokio::test]
async fn reads_a_relative_hugging_face_token_path_from_the_session_folder() {
    let session = tempfile::tempdir().expect("session dir");
    std::fs::create_dir_all(session.path().join("hf")).expect("hf dir");
    std::fs::write(session.path().join("hf").join("token"), "session-token\n").expect("token");
    let token = find_hugging_face_token(
        &|name| (name == "HF_TOKEN_PATH").then(|| "hf/token".to_owned()),
        std::path::Path::new("/nonexistent"),
        session.path(),
    )
    .await;
    assert_eq!(token.as_deref(), Some("session-token"));
    let token = find_hugging_face_token(
        &|name| (name == "HF_HOME").then(|| "hf".to_owned()),
        std::path::Path::new("/nonexistent"),
        session.path(),
    )
    .await;
    assert_eq!(token.as_deref(), Some("session-token"));
}

#[tokio::test]
async fn stops_watching_server_events_when_a_load_future_is_dropped() {
    let senders: Arc<Mutex<Vec<Sender>>> = Arc::default();
    let streams = senders.clone();
    let (fetch, _) = fake(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            (_, "/models/sse") => event_stream(&streams),
            ("POST", "/models/load") => json_ok(json!({"success": true})),
            (_, "/models") => {
                json_ok(json!({"data": [{"id": "test-model", "status": {"value": "loading"}}]}))
            }
            _ => not_found(),
        },
    );
    let client = LlamaClient::new(URL, None, fetch).unwrap();
    let pending = tokio::spawn(async move {
        client
            .load_and_wait("test-model", Arc::new(|_: LlamaProgress| {}), None)
            .await
    });
    for _ in 0..200 {
        if !senders.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(senders.lock().len(), 1);
    pending.abort();
    let _ = pending.await;
    for _ in 0..200 {
        if senders.lock()[0].is_closed() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the server event stream stayed open after the load future was dropped");
}

#[tokio::test]
async fn updates_the_catalog_with_router_autoload_and_loaded_model_props() {
    let (fetch, _) = fake(|seen| match seen.path.as_str() {
        "/props" if seen.query.contains_key("model") => {
            json_ok(json!({"chat_template": "{% if enable_thinking %}think{% endif %}"}))
        }
        "/props" => json_ok(json!({"role": "router", "models_autoload": true})),
        _ => not_found(),
    });
    let controller = make_controller(fetch.clone());
    let client = LlamaClient::new(URL, None, fetch).unwrap();
    let listed = catalog(json!([
        {"id": "loaded", "status": {"value": "loaded"}, "meta": {"n_ctx": 32768}},
        {"id": "sleepy", "status": {"value": "unloaded"}}
    ]));
    controller
        .update_catalog(&client, &listed, &CancellationToken::new())
        .await
        .unwrap();
    let models = controller.get_models();
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["loaded", "sleepy"]);
    assert!(models[0].reasoning);
}

type ManagerReply = (&'static str, &'static [&'static str], Option<&'static str>);

struct ManagerPrompts(Mutex<VecDeque<ManagerReply>>);

impl ExtensionUIContext for ManagerPrompts {
    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        Box::pin(async move {
            let (expected_title, expected_options, reply) = self.0.lock().pop_front().unwrap();
            let (title, options) = match request {
                UiRequest::Select { title, options, .. } => (title, options),
                UiRequest::Input { title, .. } => (title, Vec::new()),
                _ => panic!("unexpected prompt"),
            };
            assert_eq!(title, expected_title);
            assert_eq!(options, expected_options);
            Ok(reply.map_or(UiResponse::None, |label| UiResponse::Text(label.to_owned())))
        })
    }
}

#[tokio::test]
async fn retries_llama_catalog_and_honors_cancel_and_back_without_changing_models() {
    let (fetch, requests) = fake({
        let failed = std::sync::atomic::AtomicBool::new(false);
        move |seen| match seen.raw.as_str() {
            "/models" if !failed.swap(true, std::sync::atomic::Ordering::SeqCst) => {
                Err(StreamError::new("fetch failed"))
            }
            "/models" => json_ok(json!({"data": [
                {"id":"old", "status":{"value":"loaded"}},
                {"id":"new", "status":{"value":"unloaded"}}
            ]})),
            "/props" | "/props?model=old&autoload=false" => json_ok(json!({})),
            "/api/models/owner/model?blobs=true" => {
                json_ok(json!({"id": "owner/model", "gated": "manual"}))
            }
            _ => panic!("unexpected request {}", seen.raw),
        }
    });
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let runner = ExtensionRunner::new(environment.clone());
    runner
        .register_extension(
            "builtin:llama.cpp",
            create_llama_extension(LlamaExtensionOptions {
                fetch: Some(fetch.get().unwrap()),
                hugging_face_url: Some(URL.to_owned()),
                ..Default::default()
            }),
        )
        .unwrap();
    let runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory(
                    [(LLAMA_PROVIDER_ID.to_owned(), credential(URL))],
                    AuthStorageContext::empty(),
                )
                .unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runner
        .bind_core(CoreBindings {
            model_runtime: Some(Arc::new(Mutex::new(runtime))),
            ..Default::default()
        })
        .await
        .unwrap();
    let menu = "llama.cpp models\nhttp://127.0.0.1:9931";
    let models: &[&str] = &["old · loaded", "new", "Download model…"];
    let ui = Arc::new(ManagerPrompts(Mutex::new(VecDeque::from([
        (
            "llama.cpp unavailable\nhttp://127.0.0.1:9931\n\nCould not connect to the server.",
            &["Retry", "Close"][..],
            Some("Retry"),
        ),
        (menu, models, Some("new")),
        (
            "1 model is loaded",
            &["Unload all and load", "Keep loaded and load", "Cancel"],
            Some("Cancel"),
        ),
        (menu, models, Some("Download model…")),
        ("Download model", &[], Some("owner/model")),
        (
            "Hugging Face access required\nowner/model\n\nManual approval is required at:\nhttps://huggingface.co/owner/model\n\nThe llama.cpp server needs HF_TOKEN with access.",
            &["Continue", "Back"],
            Some("Back"),
        ),
        (menu, models, None),
    ]))));
    runner.set_ui_context(Some(ui.clone()), ExtensionMode::Tui);
    let command = runner.get_command("llama").unwrap();
    (command.command.options.handler)((String::new(), runner.create_command_context()))
        .await
        .unwrap();
    assert!(ui.0.lock().is_empty());
    let requests = requests.lock();
    assert_eq!(
        requests
            .iter()
            .filter(|(_, path, _)| path == "/models")
            .count(),
        4
    );
    assert!(requests.iter().all(|(method, _, _)| method == "GET"));
}
