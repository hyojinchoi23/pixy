use std::{path::PathBuf, sync::Arc};

use bytes::Bytes;
use futures::{future::BoxFuture, stream};
use parking_lot::Mutex;
use pixy_ai::{
    auth::{
        context::EmptyAuthContext,
        resolve::AuthResolutionOverrides,
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthResult, Credential,
            ModelAuth, OAuthCredential, ProviderAuth,
        },
    },
    providers::all::{builtin_providers, get_all_builtin_models},
    types::{
        AnyModel, AssistantImages, ClassifierAnswer, ClassifierContext, ClassifierModel,
        ClassifierOptions, ClassifierResult, ImageModel, ImagesContext, ImagesOptions, ModelType,
        OneShotStopReason, StreamError, TranscriptContext,
    },
    utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
};
use pixy_core::core::{
    model_registry::ModelRegistry,
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    provider_composer::{ModelProvider, ProviderConfigInput},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::support::{environment, model, model_value, storage};

struct ReplyFetch {
    requests: Mutex<Vec<HttpRequest>>,
    content_type: &'static str,
    body: String,
}

impl ReplyFetch {
    fn json(body: Value) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::default(),
            content_type: "application/json",
            body: body.to_string(),
        })
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().clone()
    }
}

impl Fetch for ReplyFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.requests.lock().push(request.clone());
        let body = Bytes::from(self.body.clone());
        let headers =
            HttpHeaders::from([("content-type".to_owned(), self.content_type.to_owned())]);
        Box::pin(async move {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers,
                },
                body: Some(Box::pin(stream::once(async move { Ok(body) }))),
            })
        })
    }
}

struct Fixture {
    runtime: ModelRuntime,
    _dir: TempDir,
}

async fn create_runtime(models_json: Option<Value>) -> Fixture {
    create_runtime_with_credentials(models_json, []).await
}

async fn create_runtime_with_credentials(
    models_json: Option<Value>,
    credentials: impl IntoIterator<Item = (String, Credential)>,
) -> Fixture {
    let dir = TempDir::new().unwrap();
    let path: Option<PathBuf> = models_json.map(|value| {
        let path = dir.path().join("models.json");
        std::fs::write(&path, value.to_string()).unwrap();
        path
    });
    let runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(storage(credentials)),
            models_path: path.map_or(ModelsPath::Disabled, ModelsPath::File),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Fixture { runtime, _dir: dir }
}

const CUSTOM_CHAT_ID: &str = "custom-chat";

fn custom_chat_catalog(provider: &str) -> Value {
    assert!(
        get_all_builtin_models(provider)
            .iter()
            .all(|model| model.id() != CUSTOM_CHAT_ID)
    );
    json!({
        "providers": {
            provider: { "models": [model_value(provider, CUSTOM_CHAT_ID)] }
        }
    })
}

async fn assert_custom_chat_is_available(runtime: &mut ModelRuntime, provider: &str) {
    assert!(
        runtime
            .get_available(Some(provider), Default::default())
            .await
            .unwrap()
            .iter()
            .any(|model| model.id == CUSTOM_CHAT_ID)
    );
    assert!(
        runtime
            .get_available_of_type_snapshot(ModelType::Chat, Some(provider))
            .iter()
            .any(|model| model.id() == CUSTOM_CHAT_ID)
    );
}

#[tokio::test]
async fn lists_custom_openai_models_with_only_an_api_key() {
    let provider = "openai";
    let api_key = Credential::ApiKey(ApiKeyCredential {
        key: Some("test-key".to_owned()),
        env: None,
    });
    let mut fixture = create_runtime_with_credentials(
        Some(custom_chat_catalog(provider)),
        [(provider.to_owned(), api_key)],
    )
    .await;
    assert_custom_chat_is_available(&mut fixture.runtime, provider).await;

    fixture
        .runtime
        .register_provider(
            provider,
            crate::support::provider_config(
                "https://example.invalid",
                "openai-completions",
                &["extension-chat"],
            ),
        )
        .unwrap();
    assert!(
        fixture
            .runtime
            .get_available_snapshot()
            .iter()
            .any(|model| model.provider == provider && model.id == "extension-chat")
    );
}

#[tokio::test]
async fn lists_custom_copilot_models_without_account_model_ids() {
    let provider = "github-copilot";
    let oauth = Credential::OAuth(OAuthCredential {
        refresh: "test-refresh".to_owned(),
        access: "test-access".to_owned(),
        expires: f64::MAX,
        extra: Default::default(),
    });
    let mut fixture = create_runtime_with_credentials(
        Some(custom_chat_catalog(provider)),
        [(provider.to_owned(), oauth)],
    )
    .await;
    assert_custom_chat_is_available(&mut fixture.runtime, provider).await;
}

#[tokio::test]
async fn lists_builtin_providers_in_runtime_order_with_their_display_names() {
    let fixture = create_runtime(None).await;
    let providers: Vec<_> = fixture
        .runtime
        .get_providers()
        .map(|provider| (provider.id.as_str(), provider.name.as_str()))
        .collect();
    assert_eq!(
        providers,
        [
            ("amazon-bedrock", "Amazon Bedrock"),
            ("ant-ling", "Ant Ling"),
            ("anthropic", "Anthropic"),
            ("azure", "Azure"),
            ("baseten", "Baseten"),
            ("cerebras", "Cerebras"),
            ("cloudflare-ai-gateway", "Cloudflare AI Gateway"),
            ("cloudflare-workers-ai", "Cloudflare Workers AI"),
            ("deepseek", "DeepSeek"),
            ("fireworks", "Fireworks"),
            ("github-copilot", "GitHub Copilot"),
            ("google", "Google"),
            ("google-vertex", "Google Vertex AI"),
            ("groq", "Groq"),
            ("huggingface", "Hugging Face"),
            ("kimi-coding", "Kimi For Coding"),
            ("meta", "Meta"),
            ("minimax", "MiniMax"),
            ("minimax-cn", "MiniMax CN"),
            ("mistral", "Mistral"),
            ("moonshotai", "Moonshot AI"),
            ("moonshotai-cn", "Moonshot AI CN"),
            ("nvidia", "NVIDIA"),
            ("openai", "OpenAI"),
            ("openai-codex", "OpenAI Codex"),
            ("opencode", "OpenCode Zen"),
            ("opencode-go", "OpenCode Go"),
            ("openrouter", "OpenRouter"),
            ("qwen-token-plan", "Qwen Token Plan Team"),
            ("qwen-token-plan-cn", "Qwen Token Plan Team CN"),
            ("qwen-token-plan-individual", "Qwen Token Plan Individual"),
            (
                "qwen-token-plan-individual-cn",
                "Qwen Token Plan Individual CN",
            ),
            ("together", "Together"),
            ("typesafe", "TypeSafe"),
            ("vercel-ai-gateway", "Vercel AI Gateway"),
            ("xai", "xAI"),
            ("xiaomi", "Xiaomi"),
            ("xiaomi-token-plan-ams", "Xiaomi Token Plan AMS"),
            ("xiaomi-token-plan-cn", "Xiaomi Token Plan CN"),
            ("xiaomi-token-plan-sgp", "Xiaomi Token Plan SGP"),
            ("zai", "Z.AI"),
            ("zai-coding-cn", "Z.AI Coding CN"),
        ]
    );
}

#[tokio::test]
async fn exposes_native_model_capabilities_for_each_builtin_provider() {
    let fixture = create_runtime(None).await;
    for native in builtin_providers(Arc::new(EmptyAuthContext)) {
        let provider = fixture
            .runtime
            .get_provider(native.id())
            .unwrap_or_else(|| {
                panic!("missing builtin provider {}", native.id());
            });
        assert_eq!(
            (
                provider.images.is_some(),
                provider.classifier.is_some(),
                provider.available_models.is_some(),
            ),
            (
                native.images().is_some(),
                native.classifier().is_some(),
                native.has_filter_all_models() || native.has_filter_models(),
            ),
            "{}",
            native.id()
        );
    }
}

fn classifier_context() -> ClassifierContext {
    serde_json::from_value(json!({
        "state": {"text": "Looks good"},
        "questions": {"approved": {
            "type": "bool", "instructions": "Does this express approval?",
            "criteria": {"true": "Approval", "false": "No approval"},
        }},
    }))
    .unwrap()
}

fn image_classifier_context() -> ClassifierContext {
    let mut context = classifier_context();
    context.images = Some(vec![
        serde_json::from_value(json!({"data": "cG5n", "mimeType": "image/png"})).unwrap(),
    ]);
    context
}

fn classifier_of(runtime: &ModelRuntime, provider: &str, id: &str) -> Arc<ClassifierModel> {
    match runtime.get_model_of_type(ModelType::Classifier, provider, id) {
        Some(AnyModel::Classifier(model)) => model,
        _ => panic!("missing {provider}/{id} classifier"),
    }
}

fn image_of(runtime: &ModelRuntime, provider: &str, id: &str) -> Arc<ImageModel> {
    match runtime.get_model_of_type(ModelType::Image, provider, id) {
        Some(AnyModel::Image(model)) => model,
        _ => panic!("missing {provider}/{id} image model"),
    }
}

fn options_with(fetch: &Arc<ReplyFetch>) -> ClassifierOptions {
    let mut options = ClassifierOptions::default();
    options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
    options
}

async fn capture_image_request(
    fixture: &mut Fixture,
    provider: &str,
    id: &str,
) -> (HttpRequest, ClassifierResult) {
    fixture
        .runtime
        .set_runtime_api_key(provider, "secret".into());
    let model = classifier_of(&fixture.runtime, provider, id);
    let fetch = ReplyFetch::json(json!({"answers": {"approved": {"type": "noul", "noul": 0.8}}}));
    let result = fixture
        .runtime
        .one_shot_access(provider)
        .classify(model, image_classifier_context(), options_with(&fetch))
        .await;
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    let requests = fetch.requests();
    assert_eq!(requests.len(), 1);
    (requests[0].clone(), result)
}

#[tokio::test]
async fn lists_jev_separately_and_classifies_with_runtime_resolved_auth() {
    let mut fixture = create_runtime(None).await;
    let jev = classifier_of(&fixture.runtime, "typesafe", "jev-latest");
    assert!(
        fixture
            .runtime
            .get_model("typesafe", "jev-latest")
            .is_none()
    );

    let unconfigured = fixture
        .runtime
        .one_shot_access("typesafe")
        .classify(
            jev.clone(),
            classifier_context(),
            ClassifierOptions::default(),
        )
        .await;
    assert_eq!(unconfigured.stop_reason, OneShotStopReason::Error);
    assert!(
        unconfigured
            .error_message
            .expect("error")
            .contains("not configured")
    );

    fixture
        .runtime
        .set_runtime_api_key("typesafe", "sk-typesafe".into());
    let available = fixture
        .runtime
        .get_available_of_type_snapshot(ModelType::Classifier, Some("typesafe"));
    assert_eq!(
        available
            .iter()
            .map(|model| model.id().to_owned())
            .collect::<Vec<_>>(),
        ["jev-latest"]
    );
    let fetch = ReplyFetch::json(json!({"answers": {"approved": {"type": "noul", "noul": 0.8}}}));
    let result = fixture
        .runtime
        .one_shot_access("typesafe")
        .classify(jev, classifier_context(), options_with(&fetch))
        .await;
    assert_eq!(
        fetch.requests()[0].headers["authorization"],
        "Bearer sk-typesafe"
    );
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.8 }
    );
}

#[tokio::test]
async fn keeps_open_routers_image_form_when_models_json_routes_open_router_through_a_proxy() {
    let mut fixture = create_runtime(Some(
        json!({"providers": {"openrouter": {"baseUrl": "https://proxy.example.com/v1"}}}),
    ))
    .await;

    let (request, _) = capture_image_request(&mut fixture, "openrouter", "typesafe/jev-1.14").await;

    assert_eq!(request.url, "https://proxy.example.com/v1/systemone");
    assert_eq!(
        request.body["state"],
        json!([
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,cG5n"}},
            {"text": "Looks good"},
        ])
    );
    assert!(request.body.get("assets").is_none());
    assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
}

#[tokio::test]
async fn applies_provider_compat_from_models_json_to_classifier_models() {
    let mut fixture = create_runtime(Some(json!({
        "providers": {"typesafe": {
            "baseUrl": "https://proxy.example.com/v1",
            "compat": {"imageInput": "state-image-urls", "sendImageOptInHeader": false},
        }},
    })))
    .await;

    let (request, _) = capture_image_request(&mut fixture, "typesafe", "jev-latest").await;

    assert_eq!(request.url, "https://proxy.example.com/v1/systemone");
    assert_eq!(
        request.body["state"],
        json!([
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,cG5n"}},
            {"text": "Looks good"},
        ])
    );
    assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
}

fn test_image(provider: &str, id: &str) -> ImageModel {
    serde_json::from_value(json!({
        "id": id, "name": id, "api": "test-images", "provider": provider,
        "baseUrl": "https://images.test/v1", "input": ["text"], "output": ["image"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
    }))
    .unwrap()
}

fn test_classifier(provider: &str, id: &str) -> ClassifierModel {
    serde_json::from_value(json!({
        "id": id, "name": id, "api": "test-classifier", "provider": provider,
        "baseUrl": "https://classifier.test/v1", "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}, "contextWindow": 1000,
    }))
    .unwrap()
}

fn images_context() -> ImagesContext {
    serde_json::from_value(json!({"input": [{"type": "text", "text": "a red circle"}]})).unwrap()
}

type Observed = Arc<Mutex<Vec<(Option<String>, Value)>>>;

struct RecordingOperations {
    observed: Observed,
}

impl RecordingOperations {
    fn record(&self, stream: &pixy_ai::types::StreamOptions) {
        self.observed.lock().push((
            stream.api_key.clone(),
            serde_json::to_value(&stream.headers).unwrap(),
        ));
    }
}

impl pixy_ai::models::ProviderImages for RecordingOperations {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        _context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        self.record(&options.stream);
        Box::pin(async move { ok_image_result(&model) })
    }
}

impl pixy_ai::models::ProviderClassifier for RecordingOperations {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        _context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        self.record(&options.stream);
        Box::pin(async move {
            ClassifierResult {
                api: model.api.clone(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                answers: [(
                    "approved".to_owned(),
                    ClassifierAnswer::Bool { probability: 0.9 },
                )]
                .into_iter()
                .collect(),
                usage: None,
                response_id: None,
                stop_reason: OneShotStopReason::Stop,
                error_message: None,
                timestamp: 0,
            }
        })
    }
}

fn ok_image_result(model: &ImageModel) -> AssistantImages {
    serde_json::from_value(json!({
        "api": model.api, "provider": model.provider, "model": model.id,
        "output": [{"type": "image", "data": "aGk=", "mimeType": "image/png"}],
        "stopReason": "stop", "timestamp": 0,
    }))
    .unwrap()
}

struct AmbientKey;

impl ApiKeyAuth for AmbientKey {
    fn name(&self) -> &str {
        "Mixed key"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async {
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth::default(),
                env: None,
                source: None,
            }))
        })
    }
}

struct StoredKeyOnly;

impl ApiKeyAuth for StoredKeyOnly {
    fn name(&self) -> &str {
        "Pixels key"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            Ok(credential
                .and_then(|credential| credential.key.clone())
                .map(|key| AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some(key),
                        ..Default::default()
                    },
                    env: None,
                    source: Some("stored".into()),
                }))
        })
    }
}

fn api_key_auth(auth: impl ApiKeyAuth + 'static) -> ProviderAuth {
    ProviderAuth {
        api_key: Some(Arc::new(auth)),
        oauth: None,
    }
}

#[tokio::test]
async fn lists_built_in_open_router_image_models_separately_from_chat_models() {
    let fixture = create_runtime(None).await;
    let runtime = &fixture.runtime;

    let images = runtime.get_models_of_type(ModelType::Image, Some("openrouter"));
    assert!(!images.is_empty());
    let first = images[0].id().to_owned();
    assert_eq!(
        runtime
            .get_model_of_type(ModelType::Image, "openrouter", &first)
            .map(|found| found.to_value()),
        Some(images[0].to_value())
    );
    assert_eq!(
        runtime
            .get_model("openrouter", "google/gemini-3-pro-image")
            .expect("chat")
            .api,
        "openai-completions"
    );
    assert!(
        runtime
            .get_model_of_type(ModelType::Image, "openrouter", "google/gemini-3-pro-image")
            .is_some_and(|found| found.model_type() == ModelType::Image)
    );
    let classifiers = runtime.get_models_of_type(ModelType::Classifier, Some("openrouter"));
    assert_eq!(
        runtime.get_models(Some("openrouter")).len() + images.len() + classifiers.len(),
        get_all_builtin_models("openrouter").len()
    );
}

#[tokio::test]
async fn extension_model_lists_replace_undeclared_models_of_every_operation() {
    let mut fixture = create_runtime(None).await;
    let runtime = &mut fixture.runtime;
    let chat = model(model_value("mixed", "built-in-chat"));
    let mut provider = ModelProvider::new("mixed", "Mixed", api_key_auth(AmbientKey))
        .with_other_models(vec![
            AnyModel::Image(Arc::new(test_image("mixed", "built-in-image"))),
            AnyModel::Classifier(Arc::new(test_classifier("mixed", "built-in-classifier"))),
        ]);
    provider.models = vec![Arc::new(chat)];
    runtime.register_native_provider(provider).unwrap();

    runtime
        .register_provider(
            "mixed",
            ProviderConfigInput {
                api_key: Some("extension-secret".into()),
                models: Some(vec![crate::support::definition(json!({
                    "id": "extension-chat", "name": "Extension chat", "api": "openai-completions",
                    "baseUrl": "https://chat-proxy.test/v1", "reasoning": false, "input": ["text"],
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                    "contextWindow": 1000, "maxTokens": 100,
                }))]),
                ..Default::default()
            },
        )
        .unwrap();

    let chat_ids: Vec<String> = runtime
        .get_models(Some("mixed"))
        .iter()
        .map(|model| model.id.clone())
        .collect();
    assert_eq!(chat_ids, ["extension-chat"]);
    assert_eq!(
        runtime
            .get_model("mixed", "extension-chat")
            .unwrap()
            .base_url,
        "https://chat-proxy.test/v1"
    );
    assert!(
        runtime
            .get_models_of_type(ModelType::Image, Some("mixed"))
            .is_empty()
    );
    assert!(
        runtime
            .get_models_of_type(ModelType::Classifier, Some("mixed"))
            .is_empty()
    );
}

#[tokio::test]
async fn registers_extension_image_and_classifier_models_with_their_implementations() {
    let mut fixture = create_runtime(None).await;
    let observed: Observed = Arc::default();
    let operations = Arc::new(RecordingOperations {
        observed: observed.clone(),
    });
    let mut image = serde_json::to_value(test_image("ignored", "shared")).unwrap();
    image["type"] = json!("image");
    image["headers"] = json!({"X-Operation": "image"});
    let mut classifier = serde_json::to_value(test_classifier("ignored", "shared")).unwrap();
    classifier["type"] = json!("classifier");
    classifier["headers"] = json!({"X-Operation": "classifier"});
    fixture
        .runtime
        .register_provider(
            "extension-operations",
            ProviderConfigInput {
                api_key: Some("extension-secret".into()),
                other_models: Some(vec![
                    AnyModel::from_value(image).unwrap(),
                    AnyModel::from_value(classifier).unwrap(),
                ]),
                images: Some(operations.clone()),
                classifier: Some(operations),
                ..Default::default()
            },
        )
        .unwrap();

    let runtime = &fixture.runtime;
    let image = image_of(runtime, "extension-operations", "shared");
    let classifier = classifier_of(runtime, "extension-operations", "shared");
    let access = runtime.one_shot_access("extension-operations");
    let generated = access
        .generate_images(image, images_context(), ImagesOptions::default())
        .await;
    let classified = access
        .classify(
            classifier,
            classifier_context(),
            ClassifierOptions::default(),
        )
        .await;

    assert_eq!(generated.stop_reason, OneShotStopReason::Stop);
    assert_eq!(classified.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        *observed.lock(),
        vec![
            (
                Some("extension-secret".to_owned()),
                json!({"X-Operation": "image"})
            ),
            (
                Some("extension-secret".to_owned()),
                json!({"X-Operation": "classifier"})
            ),
        ]
    );
}

#[tokio::test]
async fn generates_images_through_a_native_provider_with_runtime_resolved_auth() {
    let mut fixture = create_runtime(None).await;
    let observed: Observed = Arc::default();
    let provider = ModelProvider::new("pixels", "Pixels", api_key_auth(StoredKeyOnly))
        .with_other_models(vec![AnyModel::Image(Arc::new(test_image(
            "pixels", "flux",
        )))])
        .with_images(Arc::new(RecordingOperations {
            observed: observed.clone(),
        }));
    fixture.runtime.register_native_provider(provider).unwrap();
    let flux = image_of(&fixture.runtime, "pixels", "flux");

    let unconfigured = fixture
        .runtime
        .one_shot_access("pixels")
        .generate_images(flux.clone(), images_context(), ImagesOptions::default())
        .await;
    assert_eq!(unconfigured.stop_reason, OneShotStopReason::Error);
    assert!(
        unconfigured
            .error_message
            .expect("error")
            .contains("not configured")
    );
    assert!(observed.lock().is_empty());

    let signal = CancellationToken::new();
    signal.cancel();
    let mut cancelled_options = ImagesOptions::default();
    cancelled_options.stream.signal = Some(signal);
    let cancelled = fixture
        .runtime
        .one_shot_access("pixels")
        .generate_images(flux.clone(), images_context(), cancelled_options)
        .await;
    assert_eq!(cancelled.stop_reason, OneShotStopReason::Aborted);
    assert!(observed.lock().is_empty());

    fixture
        .runtime
        .set_runtime_api_key("pixels", "sk-pixels".into());
    let available = fixture
        .runtime
        .get_available_of_type_snapshot(ModelType::Image, Some("pixels"));
    assert_eq!(
        available
            .iter()
            .map(|model| model.id().to_owned())
            .collect::<Vec<_>>(),
        ["flux"]
    );
    let result = fixture
        .runtime
        .one_shot_access("pixels")
        .generate_images(flux, images_context(), ImagesOptions::default())
        .await;
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(observed.lock()[0].0.as_deref(), Some("sk-pixels"));
}

#[tokio::test]
async fn keeps_image_generation_on_a_built_in_provider_composed_with_models_json_overrides() {
    let mut fixture = create_runtime(Some(json!({
        "providers": {"openrouter": {
            "headers": {"X-Title": "pi"},
            "modelOverrides": {
                "openrouter/auto": {"name": "Auto (renamed)"},
                "google/gemini-3-pro-image": {"headers": {"X-Chat-Only": "yes"}},
            },
        }},
    })))
    .await;
    let runtime = &mut fixture.runtime;
    assert!(
        runtime
            .get_provider("openrouter")
            .expect("provider")
            .images
            .is_some()
    );
    assert_eq!(
        runtime
            .get_model("openrouter", "openrouter/auto")
            .expect("auto")
            .name,
        "Auto (renamed)"
    );
    assert!(
        !runtime
            .get_models_of_type(ModelType::Image, Some("openrouter"))
            .is_empty()
    );

    runtime.set_runtime_api_key("openrouter", "sk-or".into());
    let chat = runtime
        .get_model("openrouter", "google/gemini-3-pro-image")
        .expect("chat");
    let chat_auth = runtime
        .get_model_auth(&chat.model, AuthResolutionOverrides::default())
        .await
        .unwrap()
        .expect("chat auth");
    let image_auth = runtime
        .get_auth("openrouter", AuthResolutionOverrides::default())
        .await
        .unwrap()
        .expect("image auth");

    assert_eq!(image_auth.auth.api_key.as_deref(), Some("sk-or"));
    let headers = |auth: &AuthResult| serde_json::to_value(&auth.auth.headers).unwrap();
    assert_eq!(headers(&chat_auth)["X-Title"], "pi");
    assert_eq!(headers(&chat_auth)["X-Chat-Only"], "yes");
    assert_eq!(headers(&image_auth), json!({"X-Title": "pi"}));
}

#[tokio::test]
async fn does_not_add_image_generation_or_classification_to_composed_chat_only_providers() {
    let fixture = create_runtime(Some(
        json!({"providers": {"anthropic": {"headers": {"X-Title": "pi"}}}}),
    ))
    .await;
    let runtime = &fixture.runtime;

    let anthropic = runtime.get_provider("anthropic").expect("anthropic");
    assert!(anthropic.images.is_none());
    assert!(anthropic.classifier.is_none());
    assert!(
        runtime
            .get_provider("openrouter")
            .expect("openrouter")
            .images
            .is_some()
    );
    assert!(
        runtime
            .get_provider("typesafe")
            .expect("typesafe")
            .classifier
            .is_some()
    );
}

struct Capturing {
    fetch: Arc<ReplyFetch>,
}

const CLOUDFLARE_COMPAT_URL: &str =
    "https://gateway.ai.cloudflare.com/v1/test-account/test-gateway/compat/chat/completions";

fn sse_fetch() -> Capturing {
    let chunk = json!({
        "id": "chatcmpl-test", "object": "chat.completion.chunk", "created": 0, "model": "test",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    });
    Capturing {
        fetch: Arc::new(ReplyFetch {
            requests: Mutex::default(),
            content_type: "text/event-stream",
            body: format!("data: {chunk}\n\ndata: [DONE]\n\n"),
        }),
    }
}

async fn cloudflare_runtime() -> Fixture {
    let dir = TempDir::new().unwrap();
    let credentials = storage([(
        "cloudflare-ai-gateway".to_owned(),
        Credential::ApiKey(ApiKeyCredential {
            key: Some("test-token".into()),
            env: Some(
                [
                    (
                        "CLOUDFLARE_ACCOUNT_ID".to_owned(),
                        "test-account".to_owned(),
                    ),
                    (
                        "CLOUDFLARE_GATEWAY_ID".to_owned(),
                        "test-gateway".to_owned(),
                    ),
                ]
                .into_iter()
                .collect(),
            ),
        }),
    )]);
    let runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Fixture { runtime, _dir: dir }
}

#[tokio::test]
async fn materializes_the_cloudflare_endpoint_through_model_runtime_streaming() {
    let fixture = cloudflare_runtime().await;
    let model = fixture
        .runtime
        .get_model("cloudflare-ai-gateway", "workers-ai/@cf/zai-org/glm-5.3")
        .expect("model");
    let capture = sse_fetch();
    let mut options = pixy_ai::types::SimpleStreamOptions::default();
    options.stream.fetch = Some(capture.fetch.clone() as Arc<dyn Fetch>);

    let stream = fixture
        .runtime
        .stream_simple(model, TranscriptContext::default(), options, None, None)
        .await;
    let result = stream.result().await.expect("result");

    assert_eq!(serde_json::to_value(&result).unwrap()["stopReason"], "stop");
    let requests = capture.fetch.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, CLOUDFLARE_COMPAT_URL);
    assert_eq!(
        requests[0].headers["cf-aig-authorization"],
        "Bearer test-token"
    );
}

#[tokio::test]
async fn materializes_the_cloudflare_endpoint_after_extension_style_auth_resolution() {
    let mut fixture = cloudflare_runtime().await;
    let model = fixture
        .runtime
        .get_model("cloudflare-ai-gateway", "workers-ai/@cf/zai-org/glm-5.3")
        .expect("model");
    let auth = ModelRegistry::new(&mut fixture.runtime)
        .get_api_key_and_headers(&model.model)
        .await
        .expect("auth");
    let headers = serde_json::to_value(&auth.headers).unwrap();
    assert_eq!(headers["cf-aig-authorization"], "Bearer test-token");
    assert_eq!(headers["Authorization"], Value::Null);
    assert_eq!(headers["x-api-key"], Value::Null);

    let capture = sse_fetch();
    let mut options = pixy_ai::types::SimpleStreamOptions::default();
    options.stream.api_key = auth.api_key.clone();
    options.stream.headers = auth.headers.clone();
    options.stream.env = auth.env.clone().unwrap_or_default();
    options.stream.fetch = Some(capture.fetch.clone() as Arc<dyn Fetch>);
    let stream = pixy_ai::providers::cloudflare_stream::cloudflare_streams(
        pixy_ai::providers::api_streams::openai_completions_api(),
    )
    .stream_simple(model.model.clone(), TranscriptContext::default(), options)
    .expect("stream");
    let result = stream.result().await.expect("result");

    assert_eq!(serde_json::to_value(&result).unwrap()["stopReason"], "stop");
    let requests = capture.fetch.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, CLOUDFLARE_COMPAT_URL);
    assert_eq!(
        requests[0].headers["cf-aig-authorization"],
        "Bearer test-token"
    );
    assert!(!requests[0].headers.contains_key("authorization"));
    assert!(!requests[0].headers.contains_key("x-api-key"));
}

#[tokio::test]
async fn refuses_one_shot_calls_for_a_model_of_another_provider_before_resolving_auth() {
    let mut fixture = create_runtime(None).await;
    let observed: Observed = Arc::default();
    let provider = ModelProvider::new("pixels", "Pixels", api_key_auth(StoredKeyOnly))
        .with_other_models(vec![AnyModel::Image(Arc::new(test_image(
            "pixels", "flux",
        )))])
        .with_images(Arc::new(RecordingOperations {
            observed: observed.clone(),
        }));
    fixture.runtime.register_native_provider(provider).unwrap();
    fixture
        .runtime
        .set_runtime_api_key("pixels", "sk-pixels".into());
    let foreign_image = Arc::new(test_image("elsewhere", "flux"));
    let result = fixture
        .runtime
        .one_shot_access("pixels")
        .generate_images(foreign_image, images_context(), ImagesOptions::default())
        .await;
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(
        result
            .error_message
            .expect("error")
            .contains("does not match authenticated provider pixels")
    );
    let foreign_classifier = Arc::new(test_classifier("elsewhere", "judge"));
    let classified = fixture
        .runtime
        .one_shot_access("pixels")
        .classify(
            foreign_classifier,
            classifier_context(),
            ClassifierOptions::default(),
        )
        .await;
    assert!(
        classified
            .error_message
            .expect("error")
            .contains("does not match authenticated provider pixels")
    );
    assert!(observed.lock().is_empty());
}

struct ProxyProbe {
    seen: Arc<Mutex<Vec<Option<String>>>>,
}

impl ProxyProbe {
    fn record(&self, stream: &pixy_ai::types::StreamOptions) {
        let target = reqwest::Url::parse("https://images.test/v1").unwrap();
        self.seen.lock().push(
            stream
                .http
                .as_ref()
                .and_then(|config| config.proxy.proxy_for(&target))
                .map(|proxy| proxy.host_str().unwrap_or_default().to_owned()),
        );
    }
}

impl pixy_ai::models::ProviderImages for ProxyProbe {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        _context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        self.record(&options.stream);
        Box::pin(async move { ok_image_result(&model) })
    }
}

impl pixy_ai::models::ProviderClassifier for ProxyProbe {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        _context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        self.record(&options.stream);
        RecordingOperations {
            observed: Arc::default(),
        }
        .classify(model, classifier_context(), options)
    }
}

#[tokio::test]
async fn gives_one_shot_calls_the_session_proxy() {
    let dir = TempDir::new().unwrap();
    let runtime = ModelRuntime::create(
        &environment(dir.path(), [("HTTPS_PROXY", "http://proxy.test:3128")]),
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let probe = Arc::new(ProxyProbe { seen: seen.clone() });
    let provider = ModelProvider::new("pixels", "Pixels", api_key_auth(StoredKeyOnly))
        .with_other_models(vec![
            AnyModel::Image(Arc::new(test_image("pixels", "flux"))),
            AnyModel::Classifier(Arc::new(test_classifier("pixels", "judge"))),
        ])
        .with_images(probe.clone())
        .with_classifier(probe);
    let mut runtime = runtime;
    runtime.register_native_provider(provider).unwrap();
    runtime.set_runtime_api_key("pixels", "sk-pixels".into());
    let access = runtime.one_shot_access("pixels");
    access
        .generate_images(
            image_of(&runtime, "pixels", "flux"),
            images_context(),
            ImagesOptions::default(),
        )
        .await;
    access
        .classify(
            classifier_of(&runtime, "pixels", "judge"),
            classifier_context(),
            ClassifierOptions::default(),
        )
        .await;
    assert_eq!(
        *seen.lock(),
        vec![Some("proxy.test".to_owned()), Some("proxy.test".to_owned())]
    );
}

#[tokio::test]
async fn reads_the_session_http_settings_and_extra_ca_through_one_source() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("broken.pem"), "not a certificate").unwrap();
    let session = environment(dir.path(), [("NODE_EXTRA_CA_CERTS", "broken.pem")]);
    let runtime = ModelRuntime::create(
        &session,
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let target = reqwest::Url::parse("https://images.test/v1").unwrap();
    let proxy_host = |runtime: &ModelRuntime| {
        runtime
            .http_config()
            .unwrap()
            .proxy
            .proxy_for(&target)
            .map(|proxy| proxy.host_str().unwrap_or_default().to_owned())
    };
    assert_eq!(proxy_host(&runtime), None);

    let current: Arc<Mutex<(Option<String>, Option<u64>)>> = Arc::new(Mutex::new((
        Some("http://first.test:3128".to_owned()),
        Some(7),
    )));
    let shared = current.clone();
    runtime.set_http_settings_source(Arc::new(move || Some(shared.lock().clone())));
    assert_eq!(proxy_host(&runtime).as_deref(), Some("first.test"));
    assert_eq!(runtime.http_idle_timeout_ms(), Some(7));

    *current.lock() = (Some("http://second.test:3128".to_owned()), Some(9));
    assert_eq!(proxy_host(&runtime).as_deref(), Some("second.test"));
    assert_eq!(runtime.http_idle_timeout_ms(), Some(9));

    assert_eq!(session.extra_ca_load_count(), 1);
    assert!(
        session
            .extra_ca()
            .warning()
            .is_some_and(|warning| warning.contains("no certificates found"))
    );
}
