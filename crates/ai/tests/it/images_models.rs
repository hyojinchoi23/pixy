use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_ai::{
    auth::{
        resolve::AuthResolutionOverrides,
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthOperationOptions,
            AuthResult, ModelAuth, ProviderAuth,
        },
    },
    models::{
        CreateModelsOptions, CreateProviderOptions, Models, ModelsRefreshOptions,
        ModelsRequestTransforms, Provider, ProviderApis, ProviderImages, create_models,
        create_provider, get_model_type, has_api, is_model_type,
    },
    models_store::{InMemoryModelsStore, ModelsStore},
    providers::all::{
        builtin_models, get_all_builtin_models, get_builtin_classifier_models,
        get_builtin_image_model, get_builtin_image_models, get_builtin_models,
    },
    types::{
        AnyModel, AssistantImages, ImageModel, ImagesContext, ImagesOptions, ModelType,
        OneShotStopReason,
    },
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::support::{
    models::{FakeContext, RecordingStreams, api_model, model_from},
    one_shot::{image_model, images_context},
};

fn test_image(provider: &str, id: &str) -> Arc<ImageModel> {
    image_model(json!({
        "id": id, "name": id, "api": "test-images", "provider": provider,
        "baseUrl": "https://example.test/v1", "input": ["text"], "output": ["image"],
    }))
}

fn chat(provider: &str, id: &str) -> AnyModel {
    AnyModel::Chat(api_model("test-chat", provider, id))
}

fn image(provider: &str, id: &str) -> AnyModel {
    AnyModel::Image(test_image(provider, id))
}

fn ids(models: &[AnyModel]) -> Vec<String> {
    models.iter().map(|model| model.id().to_owned()).collect()
}

fn chat_ids(models: &[Arc<pixy_ai::types::Model>]) -> Vec<String> {
    models.iter().map(|model| model.id.clone()).collect()
}

fn ok_result(model: &ImageModel) -> AssistantImages {
    serde_json::from_value(json!({
        "api": model.api, "provider": model.provider, "model": model.id,
        "output": [{"type": "image", "data": "aGk=", "mimeType": "image/png"}],
        "stopReason": "stop", "timestamp": 0,
    }))
    .expect("images result")
}

#[derive(Clone)]
struct GenerateCall {
    options: ImagesOptions,
}

struct RecordingImages {
    calls: Arc<Mutex<Vec<GenerateCall>>>,
}

impl ProviderImages for RecordingImages {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        _context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        self.calls
            .lock()
            .expect("calls")
            .push(GenerateCall { options });
        Box::pin(async move { ok_result(&model) })
    }
}

struct EnvVarAuth(Option<&'static str>);

impl ApiKeyAuth for EnvVarAuth {
    fn name(&self) -> &str {
        "Test key"
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            let Some(var) = self.0 else {
                return Ok(Some(AuthResult {
                    session_env: None,
                    auth: ModelAuth::default(),
                    env: None,
                    source: None,
                }));
            };
            let stored = credential.and_then(|credential| credential.key.clone());
            let Some(key) = stored.or_else(|| ctx.env(var)) else {
                return Ok(None);
            };
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth {
                    api_key: Some(key),
                    ..Default::default()
                },
                env: None,
                source: Some(if credential.is_some() {
                    "stored".into()
                } else {
                    var.into()
                }),
            }))
        })
    }
}

fn env_var_auth(var: Option<&'static str>) -> ProviderAuth {
    ProviderAuth {
        api_key: Some(Arc::new(EnvVarAuth(var))),
        oauth: None,
    }
}

fn chat_api() -> ProviderApis {
    ProviderApis::ByApi(IndexMap::from([(
        "test-chat".to_owned(),
        Arc::new(RecordingStreams {
            label: "chat",
            calls: Default::default(),
        }) as _,
    )]))
}

struct ProviderSpec {
    id: &'static str,
    models: Option<Vec<AnyModel>>,
    env_var: Option<&'static str>,
    images: Vec<&'static str>,
}

fn test_provider(spec: ProviderSpec, calls: &Arc<Mutex<Vec<GenerateCall>>>) -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(spec.id, env_var_auth(spec.env_var));
    options.models = spec
        .models
        .unwrap_or_else(|| vec![image(spec.id, "model-a")]);
    options.api = Some(chat_api());
    options.images = Some(
        spec.images
            .into_iter()
            .map(|api| {
                (
                    api.to_owned(),
                    Arc::new(RecordingImages {
                        calls: calls.clone(),
                    }) as Arc<dyn ProviderImages>,
                )
            })
            .collect(),
    );
    create_provider(options).expect("provider")
}

fn simple(id: &'static str, models: Vec<AnyModel>) -> ProviderSpec {
    ProviderSpec {
        id,
        models: Some(models),
        env_var: None,
        images: vec!["test-images"],
    }
}

fn models_with_env(env: &[(&str, &str)]) -> Models {
    create_models(CreateModelsOptions {
        auth_context: Some(FakeContext::new(env, &[])),
        ..Default::default()
    })
}

fn context() -> ImagesContext {
    images_context(json!({"input": [{"type": "text", "text": "a red circle"}]}))
}

fn image_of(models: &Models, provider: &str, id: &str) -> Arc<ImageModel> {
    match models.get_model_of_type(ModelType::Image, provider, id) {
        Some(AnyModel::Image(model)) => model,
        _ => panic!("missing {provider}/{id} image model"),
    }
}

fn new_calls() -> Arc<Mutex<Vec<GenerateCall>>> {
    Arc::default()
}

#[test]
fn treats_models_without_a_type_as_chat_models() {
    let chat_value = json!({
        "id": "c", "name": "c", "api": "test-chat", "provider": "p",
        "baseUrl": "https://example.test/v1", "reasoning": false, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 1000, "maxTokens": 100,
    });
    let chat_model = model_from(chat_value.clone());
    let typed_chat = AnyModel::from_value({
        let mut value = chat_value.clone();
        value["type"] = json!("chat");
        value
    })
    .expect("typed chat");
    let untyped_chat = AnyModel::from_value(chat_value).expect("untyped chat");
    let image_model = image("p", "i");

    assert!(chat_model.model_type.is_none());
    assert_eq!(get_model_type(&untyped_chat), ModelType::Chat);
    assert_eq!(get_model_type(&typed_chat), ModelType::Chat);
    assert_eq!(get_model_type(&image_model), ModelType::Image);
    assert!(is_model_type(&untyped_chat, ModelType::Chat));
    assert!(!is_model_type(&untyped_chat, ModelType::Image));
    assert!(is_model_type(&image_model, ModelType::Image));

    let AnyModel::Image(image_inner) = &image_model else {
        panic!("image model")
    };
    let mut same_api = (**image_inner).clone();
    same_api.api = "test-chat".into();
    assert!(!has_api(&AnyModel::Image(Arc::new(same_api)), "test-chat"));
    assert!(has_api(&untyped_chat, "test-chat"));
}

#[tokio::test]
async fn lists_models_without_a_type_as_chat_models_at_create_provider_boundaries() {
    let mut options = CreateProviderOptions::new("legacy", env_var_auth(None));
    options.models = vec![chat("legacy", "static"), image("legacy", "static")];
    options.fetch_models = Some(Arc::new(|_| {
        Box::pin(async {
            Ok(vec![json!({
                "id": "dynamic", "name": "dynamic", "api": "test-chat", "provider": "legacy",
                "baseUrl": "https://example.test/v1", "reasoning": false, "input": ["text"],
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": 1000, "maxTokens": 100,
            })])
        })
    }));
    options.api = Some(chat_api());
    let provider = create_provider(options).expect("provider");
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.clone());

    assert_eq!(
        chat_ids(&provider.get_models().expect("models")),
        ["static"]
    );
    models
        .refresh(ModelsRefreshOptions {
            providers: Some(vec![provider.id().to_owned()]),
            ..Default::default()
        })
        .await;
    let listed = provider.get_models().expect("models");
    assert_eq!(chat_ids(&listed), ["static", "dynamic"]);
    assert!(listed.iter().all(|model| model.model_type.is_none()));
    assert_eq!(
        ids(&models.get_models_of_type(ModelType::Image, Some("legacy"))),
        ["static"]
    );
}

#[test]
fn lists_chat_image_and_all_models_through_typed_accessors() {
    let calls = new_calls();
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(test_provider(
        simple(
            "p1",
            vec![chat("p1", "c1"), image("p1", "i1"), image("p1", "i2")],
        ),
        &calls,
    ));
    models.set_provider(test_provider(simple("p2", vec![image("p2", "i3")]), &calls));

    assert_eq!(chat_ids(&models.get_models(None)), ["c1"]);
    assert_eq!(
        ids(&models.get_models_of_type(ModelType::Chat, None)),
        ["c1"]
    );
    assert_eq!(
        ids(&models.get_models_of_type(ModelType::Image, None)),
        ["i1", "i2", "i3"]
    );
    assert_eq!(
        ids(&models.get_models_of_type(ModelType::Image, Some("p1"))),
        ["i1", "i2"]
    );
    assert!(
        models
            .get_models_of_type(ModelType::Classifier, None)
            .is_empty()
    );
    assert_eq!(ids(&models.get_all_models(None)), ["c1", "i1", "i2", "i3"]);

    assert_eq!(
        models.get_model("p1", "c1").map(|model| model.id.clone()),
        Some("c1".into())
    );
    assert!(models.get_model("p1", "i1").is_none());
    assert_eq!(
        models
            .get_model_of_type(ModelType::Chat, "p1", "c1")
            .map(|model| model.id().to_owned()),
        Some("c1".into())
    );
    assert_eq!(
        models
            .get_model_of_type(ModelType::Image, "p1", "i1")
            .map(|model| model.id().to_owned()),
        Some("i1".into())
    );
    assert!(
        models
            .get_model_of_type(ModelType::Image, "p1", "c1")
            .is_none()
    );
}

#[tokio::test]
async fn splits_available_models_by_type() {
    let calls = new_calls();
    let mut models = models_with_env(&[("KEY", "k")]);
    models.set_provider(test_provider(
        ProviderSpec {
            env_var: Some("KEY"),
            ..simple("p1", vec![chat("p1", "c1"), image("p1", "i1")])
        },
        &calls,
    ));
    models.set_provider(test_provider(
        ProviderSpec {
            env_var: Some("MISSING"),
            ..simple("p2", vec![image("p2", "i2")])
        },
        &calls,
    ));
    let options = AuthOperationOptions::default;

    assert_eq!(
        chat_ids(
            &models
                .get_available(None, options())
                .await
                .expect("available")
        ),
        ["c1"]
    );
    assert_eq!(
        ids(&models
            .get_available_of_type(ModelType::Chat, None, options())
            .await
            .expect("chat")),
        ["c1"]
    );
    assert_eq!(
        ids(&models
            .get_available_of_type(ModelType::Image, None, options())
            .await
            .expect("image")),
        ["i1"]
    );
    assert_eq!(
        ids(&models
            .get_all_available(None, options())
            .await
            .expect("all")),
        ["c1", "i1"]
    );
}

#[tokio::test]
async fn resolves_auth_through_the_provider_and_merges_it_into_image_requests_explicit_options_win()
{
    let calls = new_calls();
    let mut models = models_with_env(&[("TEST_KEY", "env-key")]);
    models.set_provider(test_provider(
        ProviderSpec {
            env_var: Some("TEST_KEY"),
            ..simple("p1", vec![image("p1", "model-a")])
        },
        &calls,
    ));
    let model = image_of(&models, "p1", "model-a");
    let any = AnyModel::Image(model.clone());

    let resolved = models
        .get_model_auth(&any, AuthResolutionOverrides::default())
        .await
        .expect("auth")
        .expect("configured");
    assert_eq!(resolved.auth.api_key.as_deref(), Some("env-key"));
    let by_provider = models
        .get_auth(&model.provider, AuthResolutionOverrides::default())
        .await
        .expect("auth")
        .expect("configured");
    assert_eq!(by_provider.auth.api_key.as_deref(), Some("env-key"));
    let explicit = models
        .get_model_auth(
            &any,
            AuthResolutionOverrides {
                api_key: Some("explicit-key"),
                ..Default::default()
            },
        )
        .await
        .expect("auth")
        .expect("configured");
    assert_eq!(explicit.auth.api_key.as_deref(), Some("explicit-key"));

    let result = models
        .generate_images(model.clone(), context(), ImagesOptions::default())
        .await;
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        calls.lock().expect("calls")[0]
            .options
            .stream
            .api_key
            .as_deref(),
        Some("env-key")
    );

    let mut options = ImagesOptions::default();
    options.stream.api_key = Some("explicit".into());
    models.generate_images(model, context(), options).await;
    assert_eq!(
        calls.lock().expect("calls")[1]
            .options
            .stream
            .api_key
            .as_deref(),
        Some("explicit")
    );
}

struct ProviderResolvedAuth;

impl ApiKeyAuth for ProviderResolvedAuth {
    fn name(&self) -> &str {
        "Test key"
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
                auth: ModelAuth {
                    api_key: Some("provider-key".into()),
                    headers: IndexMap::from([("x-base".to_owned(), Some("1".to_owned()))]),
                    base_url: None,
                },
                env: Some(IndexMap::from([
                    ("PROVIDER_ONLY".to_owned(), "provider".to_owned()),
                    ("SHARED".to_owned(), "provider".to_owned()),
                ])),
                source: None,
            }))
        })
    }
}

#[tokio::test]
async fn merges_provider_resolved_env_and_applies_header_transforms() {
    let calls = new_calls();
    let mut options = CreateProviderOptions::new(
        "p1",
        ProviderAuth {
            api_key: Some(Arc::new(ProviderResolvedAuth)),
            oauth: None,
        },
    );
    options.models = vec![image("p1", "model-a")];
    options.images = Some(IndexMap::from([(
        "test-images".to_owned(),
        Arc::new(RecordingImages {
            calls: calls.clone(),
        }) as Arc<dyn ProviderImages>,
    )]));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(create_provider(options).expect("provider"));
    let model = image_of(&models, "p1", "model-a");

    let mut request = ImagesOptions::default();
    request.stream.api_key = Some("request-key".into());
    request.stream.env = IndexMap::from([
        ("REQUEST_ONLY".to_owned(), "request".to_owned()),
        ("SHARED".to_owned(), "request".to_owned()),
    ]);
    models
        .generate_images_with(
            model,
            context(),
            request,
            ModelsRequestTransforms {
                transform_headers: Some(Arc::new(|mut headers| {
                    Box::pin(async move {
                        headers.insert("x-extra".into(), Some("2".into()));
                        headers
                    })
                })),
            },
        )
        .await;

    let calls = calls.lock().expect("calls");
    let seen = &calls[0].options.stream;
    assert_eq!(seen.api_key.as_deref(), Some("request-key"));
    assert_eq!(
        serde_json::to_value(&seen.env).expect("env"),
        json!({"PROVIDER_ONLY": "provider", "REQUEST_ONLY": "request", "SHARED": "request"})
    );
    assert_eq!(
        serde_json::to_value(&seen.headers).expect("headers"),
        json!({"x-base": "1", "x-extra": "2"})
    );
}

#[tokio::test]
async fn returns_error_results_instead_of_rejecting() {
    let calls = new_calls();
    let mut models = models_with_env(&[]);

    let ghost = models
        .generate_images(
            test_image("ghost", "m"),
            context(),
            ImagesOptions::default(),
        )
        .await;
    assert_eq!(ghost.stop_reason, OneShotStopReason::Error);
    assert!(
        ghost
            .error_message
            .expect("error")
            .contains("Unknown provider: ghost")
    );

    models.set_provider(test_provider(
        ProviderSpec {
            env_var: Some("MISSING"),
            ..simple("p1", vec![image("p1", "model-a")])
        },
        &calls,
    ));
    let model = image_of(&models, "p1", "model-a");
    assert!(
        models
            .get_model_auth(
                &AnyModel::Image(model.clone()),
                AuthResolutionOverrides::default()
            )
            .await
            .expect("auth")
            .is_none()
    );
    let unconfigured = models
        .generate_images(model.clone(), context(), ImagesOptions::default())
        .await;
    assert_eq!(unconfigured.stop_reason, OneShotStopReason::Error);
    assert!(
        unconfigured
            .error_message
            .expect("error")
            .contains("not configured")
    );
    assert!(calls.lock().expect("calls").is_empty());

    let signal = CancellationToken::new();
    signal.cancel();
    let mut options = ImagesOptions::default();
    options.stream.signal = Some(signal);
    let cancelled = models.generate_images(model, context(), options).await;
    assert_eq!(cancelled.stop_reason, OneShotStopReason::Aborted);
    assert!(calls.lock().expect("calls").is_empty());

    let mut chat_only = CreateProviderOptions::new("chat-only", env_var_auth(None));
    chat_only.models = vec![image("chat-only", "i")];
    chat_only.api = Some(chat_api());
    models.set_provider(create_provider(chat_only).expect("provider"));
    let unsupported = models
        .generate_images(
            image_of(&models, "chat-only", "i"),
            context(),
            ImagesOptions::default(),
        )
        .await;
    assert_eq!(unsupported.stop_reason, OneShotStopReason::Error);
    assert!(
        unsupported
            .error_message
            .expect("error")
            .contains("does not support image generation")
    );

    models.set_provider(test_provider(
        ProviderSpec {
            images: vec!["other-images"],
            ..simple("wrong-api", vec![image("wrong-api", "i")])
        },
        &calls,
    ));
    let missing_api = models
        .generate_images(
            image_of(&models, "wrong-api", "i"),
            context(),
            ImagesOptions::default(),
        )
        .await;
    assert_eq!(missing_api.stop_reason, OneShotStopReason::Error);
    assert!(
        missing_api
            .error_message
            .expect("error")
            .contains("no image generation implementation for \"test-images\"")
    );
}

#[test]
fn requires_at_least_one_concrete_operation_implementation() {
    let message = "at least one of \"api\", \"images\", or \"classifiers\"";
    let empty = |configure: fn(&mut CreateProviderOptions)| {
        let mut options = CreateProviderOptions::new("empty", env_var_auth(None));
        configure(&mut options);
        match create_provider(options) {
            Err(error) => error.message,
            Ok(_) => panic!("expected the provider to be rejected"),
        }
    };
    assert!(empty(|_| {}).contains(message));
    assert!(
        empty(|options| options.api = Some(ProviderApis::ByApi(IndexMap::new()))).contains(message)
    );
    assert!(empty(|options| options.images = Some(IndexMap::new())).contains(message));
    assert!(empty(|options| options.classifiers = Some(IndexMap::new())).contains(message));
}

#[tokio::test]
async fn supports_dynamic_providers_listing_image_models_via_refresh() {
    let fetches = Arc::new(Mutex::new(0usize));
    let counter = fetches.clone();
    let store = Arc::new(InMemoryModelsStore::default());
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store.clone()),
        ..Default::default()
    });
    let calls = new_calls();
    let mut options = CreateProviderOptions::new("dyn", env_var_auth(None));
    options.fetch_models = Some(Arc::new(move |_| {
        *counter.lock().expect("fetches") += 1;
        Box::pin(async {
            Ok(vec![
                AnyModel::Image(test_image("dyn", "listed")).to_value(),
                chat("dyn", "chat").to_value(),
            ])
        })
    }));
    options.images = Some(IndexMap::from([(
        "test-images".to_owned(),
        Arc::new(RecordingImages { calls }) as Arc<dyn ProviderImages>,
    )]));
    options.api = Some(chat_api());
    models.set_provider(create_provider(options).expect("provider"));

    assert!(models.get_all_models(Some("dyn")).is_empty());
    let result = models
        .refresh(ModelsRefreshOptions {
            providers: Some(vec!["dyn".into()]),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty());
    assert_eq!(*fetches.lock().expect("fetches"), 1);
    assert!(
        models
            .get_model_of_type(ModelType::Image, "dyn", "listed")
            .is_some()
    );
    assert!(models.get_model("dyn", "chat").is_some());
    let stored = store
        .read("dyn", AuthOperationOptions::default())
        .await
        .expect("read")
        .expect("stored");
    let stored_ids: Vec<&str> = stored
        .models
        .iter()
        .map(|model| model["id"].as_str().expect("id"))
        .collect();
    assert_eq!(stored_ids, ["listed", "chat"]);
}

#[test]
fn keeps_existing_built_in_model_reads_chat_only() {
    let chat_models = get_builtin_models("openrouter");
    let images = get_builtin_image_models("openrouter");
    let all = get_all_builtin_models("openrouter");

    assert!(!chat_models.is_empty());
    assert!(!images.is_empty());
    assert!(
        all.iter()
            .any(|model| is_model_type(model, ModelType::Image))
    );
    assert!(chat_models.iter().all(|model| model.context_window > 0));
    assert_eq!(
        chat_models.len() + images.len() + get_builtin_classifier_models("openrouter").len(),
        all.len()
    );
    assert!(get_builtin_image_model("openrouter", "black-forest-labs/flux.2-pro").is_some());
}

#[tokio::test]
async fn built_in_models_expose_open_router_image_models_under_the_openrouter_provider() {
    let models = builtin_models(CreateModelsOptions {
        auth_context: Some(FakeContext::new(&[("OPENROUTER_API_KEY", "or-key")], &[])),
        ..Default::default()
    });
    let provider = models.get_provider("openrouter").expect("openrouter");
    let images = models.get_models_of_type(ModelType::Image, Some("openrouter"));
    assert!(!images.is_empty());
    assert!(
        provider
            .get_all_models()
            .expect("all")
            .iter()
            .any(|model| is_model_type(model, ModelType::Image))
    );
    assert!(images.iter().all(|model| {
        matches!(model, AnyModel::Image(_))
            && (model.api() == "openrouter-chat-images" || model.api() == "openrouter-images")
    }));
    assert!(
        models
            .get_models_of_type(ModelType::Image, None)
            .iter()
            .filter(|model| model.api() == "openrouter-chat-images"
                || model.api() == "openrouter-images")
            .all(|model| model.provider() == "openrouter")
    );

    let chat_model = models
        .get_model("openrouter", "google/gemini-3-pro-image")
        .expect("chat");
    let image_model = models
        .get_model_of_type(ModelType::Image, "openrouter", "google/gemini-3-pro-image")
        .expect("image");
    assert_eq!(chat_model.api, "openai-completions");
    assert_eq!(image_model.api(), "openrouter-chat-images");

    let image_auth = models
        .get_model_auth(&images[0], AuthResolutionOverrides::default())
        .await
        .expect("auth")
        .expect("configured");
    let chat_auth = models
        .get_model_auth(
            &AnyModel::Chat(chat_model),
            AuthResolutionOverrides::default(),
        )
        .await
        .expect("auth")
        .expect("configured");
    assert_eq!(image_auth.auth.api_key.as_deref(), Some("or-key"));
    assert_eq!(chat_auth.auth.api_key.as_deref(), Some("or-key"));
    assert!(provider.images().is_some());
}
