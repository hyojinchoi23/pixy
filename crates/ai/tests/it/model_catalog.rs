use std::sync::{Arc, Mutex};

use futures::StreamExt;
use indexmap::IndexMap;
use pixy_ai::{
    auth::types::ProviderAuth,
    models::{
        ApiStreamOptions, CreateModelsOptions, CreateProviderOptions, ModelsRefreshOptions,
        ModelsRequestTransforms, Provider, ProviderApis, ProviderStreams, create_models,
        create_provider, get_model_type, get_supported_thinking_levels, has_api, is_model_type,
        models_are_equal,
    },
    models_generated::{model_data_generated_at, provider_catalog},
    models_store::{InMemoryModelsStore, ModelsStore, ModelsStoreEntry},
    providers::{
        all::{get_builtin_model, get_builtin_models, get_builtin_providers},
        cloudflare_stream::{cloudflare_streams, resolve_cloudflare_model},
        faux::{faux_assistant_message, faux_provider},
        opencode_headers::with_open_code_session_header,
    },
    types::{
        AnyModel, AssistantMessageEventStream, Model, ModelType, ProviderEnv, ProviderHeaders,
        SimpleStreamOptions, StreamError, ThinkingLevel, TranscriptContext,
    },
    utils::{
        identity::{ClientIdentity, get_open_code_session_headers, merge_client_identity},
        transcript::normalize_context,
    },
};
use serde_json::{Value, json};

use crate::support::models::{AmbientAuth, api_model, chat_context, done_stream};

fn builtin(provider: &str, id: &str) -> Arc<Model> {
    get_builtin_model(provider, id).unwrap_or_else(|| panic!("missing {provider}/{id}"))
}

#[test]
fn every_bundled_catalog_entry_parses_and_matches_its_file_counts() {
    let mut chat = 0;
    let mut image = 0;
    let mut classifier = 0;
    for provider in get_builtin_providers() {
        let catalog = provider_catalog(provider).expect("catalog");
        chat += catalog.models.len();
        image += catalog.image_models.len();
        classifier += catalog.classifier_models.len();
        assert!(
            catalog
                .models
                .iter()
                .all(|model| model.provider == provider)
        );
    }
    assert_eq!(
        (get_builtin_providers().len(), chat, image, classifier),
        (42, 1617, 69, 94)
    );
    assert!(model_data_generated_at().is_some_and(|generated_at| generated_at > 1_700_000_000_000));
}

#[test]
fn routes_all_github_copilot_gpt_models_through_the_responses_api() {
    let gpt_models: Vec<_> = get_builtin_models("github-copilot")
        .into_iter()
        .filter(|model| model.id.starts_with("gpt-"))
        .collect();
    assert!(!gpt_models.is_empty());
    assert!(
        gpt_models
            .iter()
            .all(|model| model.api == "openai-responses")
    );
    assert_eq!(
        builtin("github-copilot", "grok-4.5").api,
        "openai-responses"
    );
    for id in ["gpt-6-sol", "gpt-6-luna"] {
        let model = builtin("github-copilot", id);
        assert_eq!(model.api, "openai-responses");
        assert_eq!(model.context_window, 1_000_000);
        assert_eq!(model.max_tokens, 128_000);
        let levels = serde_json::to_value(&model.thinking_level_map).expect("map");
        assert_eq!(
            (&levels["off"], &levels["max"]),
            (&json!("none"), &json!("max"))
        );
    }
}

#[test]
fn derives_model_api_id_and_provider_from_grouped_model_data() {
    for id in ["grok-4.5", "grok-4.6", "grok-4.7", "grok-4.3"] {
        let model = builtin("xai", id);
        assert_eq!(model.api, "openai-responses");
        assert_eq!((model.id.as_str(), model.provider.as_str()), (id, "xai"));
    }
}

#[test]
fn exposes_glm_5_3_flash_on_the_china_coding_plan_catalog() {
    let model = builtin("zai-coding-cn", "glm-5.3-flash");
    assert_eq!(model.provider, "zai-coding-cn");
    assert_eq!(model.api, "openai-completions");
    assert_eq!(
        model.base_url,
        "https://open.bigmodel.cn/api/coding/paas/v4"
    );
    assert!(model.reasoning);
    assert_eq!(
        serde_json::to_value(&model.cost).expect("cost"),
        json!({"input": 0.15, "output": 0.5, "cacheRead": 0.03, "cacheWrite": 0.0})
    );
    assert_eq!(
        (model.context_window, model.max_tokens),
        (1_000_000, 131_072)
    );
    let compat = serde_json::to_value(&model.compat).expect("compat");
    assert_eq!(compat["maxTokensField"], "max_tokens");
    assert_eq!(compat["thinkingFormat"], "zai");
    assert_eq!(compat["zaiToolStream"], true);
}

#[test]
fn uses_api_equivalent_reference_costs_for_coding_plan_models() {
    let expected = json!({"input": 1.4, "output": 4.4, "cacheRead": 0.26, "cacheWrite": 0.0});
    let cost = |provider, id| serde_json::to_value(&builtin(provider, id).cost).expect("cost");
    assert_eq!(cost("zai", "glm-5.2"), expected);
    for provider in ["zai", "zai-coding-cn"] {
        for id in ["glm-5.3", "glm-5.4"] {
            assert_eq!(cost(provider, id), expected, "{provider}/{id}");
        }
    }
}

#[test]
fn keeps_zero_costs_for_coding_plan_models_without_a_matching_api_price() {
    let model = builtin("zai", "glm-5.2-highspeed");
    assert_eq!(
        serde_json::to_value(&model.cost).expect("cost"),
        json!({"input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0})
    );
}

#[test]
fn keeps_glm_5_2_text_only() {
    assert_eq!(
        serde_json::to_value(&builtin("baseten", "zai-org/GLM-5.2").input).expect("input"),
        json!(["text"])
    );
}

#[test]
fn registers_the_default_kimi_k3_model_via_openai_compatible_chat_completions_api() {
    let model = builtin("together", "moonshotai/Kimi-K3");
    assert_eq!(model.api, "openai-completions");
    assert_eq!(model.provider, "together");
    assert_eq!(model.base_url, "https://api.together.ai/v1");
    assert!(model.reasoning);
    assert_eq!(
        serde_json::to_value(&model.thinking_level_map).expect("map"),
        json!({"minimal": null, "low": null, "medium": null})
    );
    assert_eq!(
        serde_json::to_value(&model.input).expect("input"),
        json!(["text", "image"])
    );
    assert_eq!(
        (model.context_window, model.max_tokens),
        (1_048_576, 1_048_576)
    );
    assert_eq!(
        serde_json::to_value(&model.cost).expect("cost"),
        json!({"input": 3.0, "output": 15.0, "cacheRead": 0.3, "cacheWrite": 0.0})
    );
    assert_eq!(
        serde_json::to_value(&model.compat).expect("compat"),
        json!({
            "supportsStore": false,
            "supportsReasoningEffort": false,
            "maxTokensField": "max_tokens",
            "thinkingFormat": "together",
            "supportsStrictMode": false,
            "supportsLongCacheRetention": false,
        })
    );
}

#[test]
fn gives_every_together_reasoning_model_the_together_thinking_toggle() {
    for id in ["deepseek-ai/DeepSeek-V4.1-Flash", "zai-org/GLM-5.3"] {
        let model = builtin("together", id);
        assert!(model.reasoning);
        assert_eq!(
            serde_json::to_value(&model.thinking_level_map).expect("map"),
            json!({"minimal": null, "low": null, "medium": null})
        );
        let compat = serde_json::to_value(&model.compat).expect("compat");
        assert_eq!(compat["supportsReasoningEffort"], false);
        assert_eq!(compat["thinkingFormat"], "together");
    }
}

const XIAOMI_PROVIDERS: [&str; 4] = [
    "xiaomi",
    "xiaomi-token-plan-cn",
    "xiaomi-token-plan-ams",
    "xiaomi-token-plan-sgp",
];

#[test]
fn xiaomi_omits_deprecated_models() {
    for provider in XIAOMI_PROVIDERS {
        let ids: Vec<String> = get_builtin_models(provider)
            .iter()
            .map(|model| model.id.clone())
            .collect();
        for deprecated in ["mimo-v2-flash", "mimo-v2-omni", "mimo-v2-pro"] {
            assert!(
                !ids.iter().any(|id| id == deprecated),
                "{provider}/{deprecated}"
            );
        }
    }
}

#[test]
fn xiaomi_keeps_replacement_models() {
    for provider in XIAOMI_PROVIDERS {
        let ids: Vec<String> = get_builtin_models(provider)
            .iter()
            .map(|model| model.id.clone())
            .collect();
        for replacement in ["mimo-v2.6-flash", "mimo-v2.6-pro"] {
            assert!(
                ids.iter().any(|id| id == replacement),
                "{provider}/{replacement}"
            );
        }
    }
}

#[test]
fn xiaomi_models_reasoning_as_an_off_on_toggle() {
    for provider in XIAOMI_PROVIDERS {
        let reasoning: Vec<_> = get_builtin_models(provider)
            .into_iter()
            .filter(|model| model.reasoning)
            .collect();
        assert!(!reasoning.is_empty());
        for model in reasoning {
            assert_eq!(
                get_supported_thinking_levels(&model),
                [ThinkingLevel::Off, ThinkingLevel::High],
                "{provider}/{}",
                model.id
            );
        }
    }
}

#[test]
fn exposes_claude_opus_5_through_an_inference_profile_only() {
    let models = get_builtin_models("amazon-bedrock");
    assert!(!models.is_empty());
    assert!(
        models
            .iter()
            .any(|model| model.id == "global.anthropic.claude-opus-5")
    );
    assert!(
        !models
            .iter()
            .any(|model| model.id == "anthropic.claude-opus-5")
    );
}

struct Handwritten {
    inner: Arc<dyn Provider>,
    models: Vec<Arc<Model>>,
}

impl Provider for Handwritten {
    fn id(&self) -> &str {
        "handwritten"
    }

    fn name(&self) -> &str {
        "Handwritten"
    }

    fn auth(&self) -> &ProviderAuth {
        self.inner.auth()
    }

    fn get_models(&self) -> pixy_ai::auth::types::AuthResultValue<Vec<Arc<Model>>> {
        Ok(self.models.clone())
    }

    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.inner.stream(model, context, options)
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.inner.stream_simple(model, context, options)
    }
}

#[tokio::test]
async fn chat_models_without_a_type_work_through_a_handwritten_provider_without_get_all_models() {
    let faux = faux_provider(pixy_ai::providers::faux::RegisterFauxProviderOptions {
        provider: Some("handwritten".into()),
        ..Default::default()
    });
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(Arc::new(Handwritten {
        inner: faux.provider.clone(),
        models: faux.models.clone(),
    }));
    let models = Arc::new(models);
    let model = models
        .get_model("handwritten", &faux.models[0].id)
        .expect("model");
    assert!(model.model_type.is_none());
    let any = AnyModel::Chat(model.clone());
    assert_eq!(get_model_type(&any), ModelType::Chat);
    assert!(has_api(&any, &model.api));
    let typed = AnyModel::Chat(Arc::new(Model {
        model_type: Some(pixy_ai::types::ChatModelType::Chat),
        ..(*model).clone()
    }));
    assert!(models_are_equal(Some(&any), Some(&typed)));
    let image = AnyModel::from_value(json!({
        "type": "image", "id": model.id, "name": "n", "api": "test-images", "provider": model.provider,
        "baseUrl": "https://example.test/v1", "input": ["text"], "output": ["image"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
    }))
    .expect("image");
    assert!(!models_are_equal(Some(&any), Some(&image)));
    assert_eq!(
        models
            .get_models_of_type(ModelType::Chat, Some("handwritten"))
            .len(),
        faux.models.len()
    );
    assert_eq!(
        models.get_all_models(Some("handwritten")).len(),
        faux.models.len()
    );
    assert!(
        models
            .get_models_of_type(ModelType::Image, Some("handwritten"))
            .is_empty()
    );

    faux.set_responses(vec![
        faux_assistant_message("hi", Default::default()).into(),
    ]);
    let result = models
        .complete(
            model,
            chat_context(),
            ApiStreamOptions::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("complete");
    assert_eq!(
        result.read(|message| message.stop_reason),
        pixy_ai::types::StopReason::Stop
    );
}

#[test]
fn narrow_mixed_lists_with_is_model_type() {
    let typed_chat = AnyModel::from_value({
        let mut value =
            serde_json::to_value(&*api_model("test-chat", "p", "typed")).expect("model");
        value["type"] = json!("chat");
        value
    })
    .expect("typed chat");
    let mixed = [
        AnyModel::Chat(api_model("test-chat", "p", "c")),
        typed_chat,
        AnyModel::from_value(json!({
            "type": "image", "id": "i", "name": "i", "api": "test-images", "provider": "p",
            "baseUrl": "https://example.test/v1", "input": ["text"], "output": ["image"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        }))
        .expect("image"),
    ];
    let of_type = |model_type| -> Vec<&str> {
        mixed
            .iter()
            .filter(|model| is_model_type(model, model_type))
            .map(AnyModel::id)
            .collect()
    };
    assert_eq!(of_type(ModelType::Chat), ["c", "typed"]);
    assert_eq!(of_type(ModelType::Image), ["i"]);
    assert!(of_type(ModelType::Classifier).is_empty());
}

#[test]
fn built_in_catalog_getters_return_model_shapes_that_can_be_reassigned_within_one_api() {
    let mut model = builtin("openai", "gpt-4o-mini");
    assert_eq!(model.id, "gpt-4o-mini");
    model = builtin("openai", "gpt-4o");
    assert_eq!(model.id, "gpt-4o");
}

struct NoopStreams;

impl ProviderStreams for NoopStreams {
    fn stream(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(done_stream(&model, "ok"))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(done_stream(&model, "ok"))
    }
}

#[tokio::test]
async fn stored_and_fetched_models_of_unknown_types_are_dropped_instead_of_failing_the_refresh() {
    let chat = |id: &str| serde_json::to_value(&*api_model("test-chat", "dyn", id)).expect("chat");
    let image = |id: &str| {
        json!({
            "type": "image", "id": id, "name": id, "api": "test-images", "provider": "dyn",
            "baseUrl": "https://example.test/v1", "input": ["text"], "output": ["image"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        })
    };
    let mut future_embedding = chat("future-embedding");
    future_embedding["type"] = json!("embedding");
    let mut future_video = image("future-video");
    future_video["type"] = json!("video");
    let store = Arc::new(InMemoryModelsStore::default());
    store
        .write(
            "dyn",
            ModelsStoreEntry {
                models: vec![
                    chat("stored-chat"),
                    image("stored-image"),
                    future_embedding,
                    future_video,
                ],
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .expect("write");

    let fetched = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mut options = CreateProviderOptions::new(
        "dyn",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientAuth)),
            oauth: None,
        },
    );
    options.api = Some(ProviderApis::Single(Arc::new(NoopStreams)));
    options.fetch_models = Some(Arc::new({
        let fetched = fetched.clone();
        move |_| {
            let fetched = fetched.clone();
            Box::pin(async move { Ok(fetched.lock().expect("fetched").clone()) })
        }
    }));
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store.clone()),
        ..Default::default()
    });
    models.set_provider(create_provider(options).expect("provider"));

    let restored = models
        .refresh(ModelsRefreshOptions {
            providers: Some(vec!["dyn".into()]),
            allow_network: Some(false),
            ..Default::default()
        })
        .await;
    assert!(restored.errors.is_empty());
    let ids = |models: &pixy_ai::models::Models| -> Vec<String> {
        models
            .get_all_models(Some("dyn"))
            .iter()
            .map(|model| model.id().to_owned())
            .collect()
    };
    assert_eq!(ids(&models), ["stored-chat", "stored-image"]);

    let mut fetched_video = image("fetched-video");
    fetched_video["type"] = json!("video");
    *fetched.lock().expect("fetched") = vec![chat("fetched-chat"), fetched_video];
    let refreshed = models
        .refresh(ModelsRefreshOptions {
            providers: Some(vec!["dyn".into()]),
            ..Default::default()
        })
        .await;
    assert!(refreshed.errors.is_empty());
    assert_eq!(ids(&models), ["fetched-chat"]);
    let stored = store
        .read("dyn", Default::default())
        .await
        .expect("read")
        .expect("entry");
    assert_eq!(stored.models[0]["id"], "fetched-chat");
}

fn opencode_model() -> Arc<Model> {
    let mut model = (*api_model("test-api", "opencode", "test-model")).clone();
    model.base_url = "https://opencode.ai/zen/v1".into();
    Arc::new(model)
}

struct Recording(Arc<Mutex<Option<ProviderHeaders>>>);

impl ProviderStreams for Recording {
    fn stream(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        *self.0.lock().expect("captured") = Some(options.stream.headers);
        Ok(done_stream(&model, "ok"))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        *self.0.lock().expect("captured") = Some(options.stream.headers);
        Ok(done_stream(&model, "ok"))
    }
}

fn headers_json(captured: &Arc<Mutex<Option<ProviderHeaders>>>) -> Value {
    serde_json::to_value(captured.lock().expect("captured").clone()).expect("headers")
}

fn simple_with(update: impl FnOnce(&mut pixy_ai::types::StreamOptions)) -> SimpleStreamOptions {
    let mut options = SimpleStreamOptions::default();
    update(&mut options.stream);
    options
}

#[test]
fn open_code_maps_session_id_for_stream_and_stream_simple_requests_even_without_cache_retention() {
    let context = normalize_context(chat_context());
    for method in ["stream", "streamSimple"] {
        let captured = Arc::new(Mutex::new(None));
        let streams = with_open_code_session_header(Arc::new(Recording(captured.clone())));
        let update = |options: &mut pixy_ai::types::StreamOptions| {
            options.session_id = Some("conversation-1".into());
            options.cache_retention = Some(pixy_ai::types::CacheRetention::None);
        };
        if method == "stream" {
            let mut options = ApiStreamOptions::default();
            update(&mut options.stream);
            streams
                .stream(opencode_model(), context.clone(), options)
                .expect("stream");
        } else {
            streams
                .stream_simple(opencode_model(), context.clone(), simple_with(update))
                .expect("stream");
        }
        assert_eq!(
            headers_json(&captured),
            json!({"x-opencode-session": "conversation-1"}),
            "{method}"
        );
    }
}

#[test]
fn open_code_preserves_a_case_insensitive_caller_override() {
    let context = normalize_context(chat_context());
    for value in [Some("caller-value".to_owned()), None] {
        let captured = Arc::new(Mutex::new(None));
        let streams = with_open_code_session_header(Arc::new(Recording(captured.clone())));
        let expected = json!({"X-OpenCode-Session": value});
        streams
            .stream_simple(
                opencode_model(),
                context.clone(),
                simple_with(|options| {
                    options.session_id = Some("generated-value".into());
                    options.headers.insert("X-OpenCode-Session".into(), value);
                }),
            )
            .expect("stream");
        assert_eq!(headers_json(&captured), expected);
    }
}

#[test]
fn open_code_does_not_fabricate_a_session_header_when_session_id_is_absent() {
    let captured = Arc::new(Mutex::new(None));
    let streams = with_open_code_session_header(Arc::new(Recording(captured.clone())));
    streams
        .stream_simple(
            opencode_model(),
            normalize_context(chat_context()),
            simple_with(|options| {
                options
                    .headers
                    .insert("x-custom".into(), Some("value".into()));
            }),
        )
        .expect("stream");
    assert_eq!(headers_json(&captured), json!({"x-custom": "value"}));
}

struct CaptureBaseUrl(Arc<Mutex<Vec<String>>>);

impl ProviderStreams for CaptureBaseUrl {
    fn stream(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.0.lock().expect("urls").push(model.base_url.clone());
        Ok(done_stream(&model, "ok"))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.0.lock().expect("urls").push(model.base_url.clone());
        Ok(done_stream(&model, "ok"))
    }
}

fn cloudflare_model() -> Arc<Model> {
    let mut model = (*api_model("openai-completions", "cloudflare-ai-gateway", "model")).clone();
    model.base_url =
        "https://gateway.ai.cloudflare.com/v1/{CLOUDFLARE_ACCOUNT_ID}/{CLOUDFLARE_GATEWAY_ID}/openai"
            .into();
    Arc::new(model)
}

#[test]
fn cloudflare_streams_materialize_the_model_endpoint_before_dispatch() {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let streams = cloudflare_streams(Arc::new(CaptureBaseUrl(urls.clone())));
    let env = ProviderEnv::from([
        ("CLOUDFLARE_ACCOUNT_ID".to_owned(), "account".to_owned()),
        ("CLOUDFLARE_GATEWAY_ID".to_owned(), "gateway".to_owned()),
    ]);
    let context = normalize_context(chat_context());
    let mut options = ApiStreamOptions::default();
    options.stream.env = env.clone();
    streams
        .stream(cloudflare_model(), context.clone(), options)
        .expect("stream");
    streams
        .stream_simple(
            cloudflare_model(),
            context,
            simple_with(|options| options.env = env),
        )
        .expect("stream");
    assert_eq!(
        *urls.lock().expect("urls"),
        vec!["https://gateway.ai.cloudflare.com/v1/account/gateway/openai".to_owned(); 2]
    );
}

#[test]
fn cloudflare_streams_keep_placeholders_when_the_provider_env_does_not_resolve_them() {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let streams = cloudflare_streams(Arc::new(CaptureBaseUrl(urls.clone())));
    streams
        .stream_simple(
            cloudflare_model(),
            normalize_context(chat_context()),
            SimpleStreamOptions::default(),
        )
        .expect("stream");
    assert_eq!(
        *urls.lock().expect("urls"),
        [cloudflare_model().base_url.clone()]
    );
    let unresolved = resolve_cloudflare_model(cloudflare_model(), &ProviderEnv::new());
    assert_eq!(unresolved.base_url, cloudflare_model().base_url);
}

#[test]
fn open_code_session_headers_apply_to_opencode_targets_only() {
    let model = opencode_model();
    assert_eq!(
        serde_json::to_value(get_open_code_session_headers(&model, Some("s1"))).expect("headers"),
        json!({"x-opencode-session": "s1"})
    );
    assert!(get_open_code_session_headers(&model, None).is_empty());
    assert!(get_open_code_session_headers(&api_model("a", "other", "m"), Some("s1")).is_empty());
    let merged = merge_client_identity(
        &ClientIdentity {
            version: Some("1".into()),
            ..Default::default()
        },
        &ClientIdentity {
            version: Some("2".into()),
            ..Default::default()
        },
    );
    assert_eq!(merged.version.as_deref(), Some("2"));
}

#[tokio::test]
async fn model_streams_collect_through_models_stream() {
    let mut provider = CreateProviderOptions::new(
        "mixed",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientAuth)),
            oauth: None,
        },
    );
    provider.api = Some(ProviderApis::ByApi(IndexMap::from([(
        "api-a".to_owned(),
        Arc::new(NoopStreams) as Arc<dyn ProviderStreams>,
    )])));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(create_provider(provider).expect("provider"));
    let models = Arc::new(models);
    let stream = models.stream(
        api_model("api-a", "mixed", "m"),
        chat_context(),
        ApiStreamOptions::default(),
        ModelsRequestTransforms::default(),
    );
    assert_eq!(stream.count().await, 2);
}

struct CapturePayload(Arc<Mutex<Option<Value>>>);

impl pixy_ai::types::StreamHooks for CapturePayload {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), StreamError>> {
        *self.0.lock().expect("payload") = Some(payload.clone());
        Box::pin(async { Err(StreamError::new("payload captured")) })
    }
}

async fn capture_payload(
    model: Arc<Model>,
    api_key: &str,
    reasoning: Option<ThinkingLevel>,
) -> Value {
    let payload = Arc::new(Mutex::new(None));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(
        pixy_ai::providers::all::builtin_providers(crate::support::models::FakeContext::new(
            &[],
            &[],
        ))
        .into_iter()
        .find(|provider| provider.id() == model.provider)
        .expect("provider"),
    );
    let models = Arc::new(models);
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some(api_key.into());
    options.stream.hooks = Some(Arc::new(CapturePayload(payload.clone())));
    options.reasoning = reasoning;
    let context = serde_json::from_value(
        json!({"messages": [{"role": "user", "content": "test", "timestamp": 0}]}),
    )
    .expect("context");
    let result = models
        .complete_simple(model, context, options, ModelsRequestTransforms::default())
        .await
        .expect("complete");
    result.read(|message| assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Error));
    let captured = payload.lock().expect("payload").clone();
    captured.expect("payload captured")
}

#[tokio::test]
async fn sends_baseten_chat_template_args_with_reasoning_effort() {
    let payload = capture_payload(
        builtin("baseten", "zai-org/GLM-5.2"),
        "test-baseten-key",
        Some(ThinkingLevel::High),
    )
    .await;
    assert_eq!(
        payload["chat_template_args"],
        json!({"enable_thinking": true})
    );
    assert_eq!(payload["reasoning_effort"], "high");
}

#[tokio::test]
async fn disables_baseten_opt_in_reasoning_when_thinking_is_off() {
    let payload = capture_payload(
        builtin("baseten", "zai-org/GLM-5.2"),
        "test-baseten-key",
        None,
    )
    .await;
    assert_eq!(
        payload["chat_template_args"],
        json!({"enable_thinking": false})
    );
    assert_eq!(payload["reasoning_effort"], "none");
}

#[tokio::test]
async fn xiaomi_reasoning_models_send_a_thinking_toggle_payload() {
    for provider in XIAOMI_PROVIDERS {
        for model in get_builtin_models(provider)
            .into_iter()
            .filter(|model| model.reasoning)
        {
            let enabled =
                capture_payload(model.clone(), "test-xiaomi-key", Some(ThinkingLevel::High)).await;
            assert_eq!(
                enabled["thinking"],
                json!({"type": "enabled"}),
                "{provider}/{}",
                model.id
            );
            assert!(enabled.get("reasoning_effort").is_none());
            let disabled = capture_payload(model.clone(), "test-xiaomi-key", None).await;
            assert_eq!(
                disabled["thinking"],
                json!({"type": "disabled"}),
                "{provider}/{}",
                model.id
            );
            assert!(disabled.get("reasoning_effort").is_none());
        }
    }
}

fn env_lookup(
    provider: &str,
    values: &[(&str, &str)],
) -> (Option<Vec<&'static str>>, Option<String>) {
    let context = crate::support::models::FakeContext::new(values, &[]);
    let env = ProviderEnv::new();
    (
        pixy_ai::env_api_keys::find_env_keys(provider, &*context, &env),
        pixy_ai::env_api_keys::get_env_api_key(provider, &*context, &env),
    )
}

#[test]
fn resolves_baseten_api_key_from_the_environment() {
    let (keys, key) = env_lookup("baseten", &[("BASETEN_API_KEY", "test-baseten-key")]);
    assert_eq!(keys, Some(vec!["BASETEN_API_KEY"]));
    assert_eq!(key.as_deref(), Some("test-baseten-key"));
}

#[test]
fn resolves_together_api_key_from_the_environment() {
    let (keys, key) = env_lookup("together", &[("TOGETHER_API_KEY", "test-together-key")]);
    assert_eq!(keys, Some(vec!["TOGETHER_API_KEY"]));
    assert_eq!(key.as_deref(), Some("test-together-key"));
}
