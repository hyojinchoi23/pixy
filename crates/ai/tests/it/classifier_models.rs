use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_ai::{
    auth::{
        context::EnvContext,
        credential_store::InMemoryCredentialStore,
        types::{
            ApiKeyCredential, AuthOperationOptions, Credential, CredentialStore, OAuthCredential,
        },
    },
    models::{
        CreateModelsOptions, CreateProviderOptions, ProviderApis, ProviderClassifier,
        create_models, create_provider,
    },
    providers::all::{
        builtin_models, get_all_builtin_models, get_builtin_classifier_model,
        get_builtin_classifier_models,
    },
    types::{
        AnyModel, ClassifierAnswer, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierResult, ModelType, OneShotStopReason,
    },
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::{
    provider_support::Script,
    support::{
        models::{RecordingStreams, ambient_auth, api_model},
        one_shot::{classifier_context, classifier_model, classifier_options, json_script},
    },
};

fn context() -> ClassifierContext {
    classifier_context(json!({
        "state": {"text": "yes"},
        "questions": {"approved": {
            "type": "bool", "instructions": "Does this express approval?",
            "criteria": {"true": "Approval", "false": "No approval"},
        }},
    }))
}

fn context_with_image() -> ClassifierContext {
    classifier_context(json!({
        "state": {"text": "yes"},
        "images": [{"type": "image", "data": "aW1hZ2U=", "mimeType": "image/png"}],
        "questions": {"approved": {
            "type": "bool", "instructions": "Does this express approval?",
            "criteria": {"true": "Approval", "false": "No approval"},
        }},
    }))
}

fn test_classifier(provider: &str, id: &str) -> Arc<ClassifierModel> {
    classifier_model(json!({
        "id": id, "name": id, "api": "test-classifier", "provider": provider,
        "baseUrl": "https://example.test/v1", "input": ["text"], "contextWindow": 1000,
    }))
}

struct FnClassifier<F>(F);

impl<F> ProviderClassifier for FnClassifier<F>
where
    F: Fn(Arc<ClassifierModel>, ClassifierContext) -> ClassifierResult + Send + Sync,
{
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        _options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        let result = (self.0)(model, context);
        Box::pin(async move { result })
    }
}

fn result_for(
    model: &ClassifierModel,
    answers: IndexMap<String, ClassifierAnswer>,
) -> ClassifierResult {
    ClassifierResult {
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        answers,
        usage: None,
        response_id: None,
        stop_reason: OneShotStopReason::Stop,
        error_message: None,
        timestamp: 0,
    }
}

fn approved(probability: f64) -> IndexMap<String, ClassifierAnswer> {
    IndexMap::from([(
        "approved".to_owned(),
        ClassifierAnswer::Bool { probability },
    )])
}

fn values(models: &[AnyModel]) -> Vec<Value> {
    models.iter().map(AnyModel::to_value).collect()
}

fn classifier_of(
    models: &pixy_ai::models::Models,
    provider: &str,
    id: &str,
) -> Arc<ClassifierModel> {
    match models.get_model_of_type(ModelType::Classifier, provider, id) {
        Some(AnyModel::Classifier(model)) => model,
        _ => panic!("missing {provider} {id} classifier"),
    }
}

async fn store_with(provider: &str, credential: Credential) -> InMemoryCredentialStore {
    let store = InMemoryCredentialStore::default();
    store
        .modify(
            provider,
            Box::new(move |_| Box::pin(async move { Ok(Some(credential)) })),
            AuthOperationOptions::default(),
        )
        .await
        .expect("store credential");
    store
}

fn oauth(extra: Value) -> Credential {
    Credential::OAuth(OAuthCredential {
        access: "access".into(),
        refresh: "refresh".into(),
        expires: pixy_ai::utils::event_stream::now_ms() as f64 + 3_600_000.0,
        extra: extra.as_object().cloned().unwrap_or_default(),
    })
}

fn copilot_oauth(proxy: &str, extra: Value) -> Credential {
    let Credential::OAuth(mut credential) = oauth(extra) else {
        unreachable!()
    };
    credential.access =
        format!("tid=test;exp=9999999999;proxy-ep=proxy.{proxy}.githubcopilot.com;");
    Credential::OAuth(credential)
}

fn options_with(api_key: Option<&str>, script: &Arc<Script>) -> ClassifierOptions {
    classifier_options(api_key, script.clone() as Arc<dyn Fetch>)
}

fn sorted_ids(models: &[AnyModel]) -> Vec<String> {
    let mut ids: Vec<String> = models.iter().map(|model| model.id().to_owned()).collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn keeps_chat_and_classifier_entries_with_the_same_provider_and_id_separate() {
    let chat = api_model("test-chat", "test", "shared");
    let classifier = test_classifier("test", "shared");
    let mut options = CreateProviderOptions::new("test", ambient_auth());
    options.models = vec![
        AnyModel::Chat(chat),
        AnyModel::Classifier(classifier.clone()),
    ];
    options.api = Some(ProviderApis::ByApi(IndexMap::from([(
        "test-chat".to_owned(),
        Arc::new(RecordingStreams {
            label: "chat",
            calls: Default::default(),
        }) as _,
    )])));
    options.classifiers = Some(IndexMap::from([(
        "test-classifier".to_owned(),
        Arc::new(FnClassifier(|model: Arc<ClassifierModel>, _| {
            result_for(&model, approved(0.9))
        })) as Arc<dyn ProviderClassifier>,
    )]));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(create_provider(options).expect("provider"));

    let listed = models.get_model("test", "shared").expect("chat model");
    assert_eq!(AnyModel::Chat(listed).model_type(), ModelType::Chat);
    let found = models
        .get_model_of_type(ModelType::Classifier, "test", "shared")
        .expect("classifier model");
    assert_eq!(found.model_type(), ModelType::Classifier);
    assert_eq!(
        values(&models.get_models_of_type(ModelType::Classifier, None)),
        vec![AnyModel::Classifier(classifier.clone()).to_value()]
    );
    assert_eq!(models.get_all_models(None).len(), 2);
    assert_eq!(
        values(
            &models
                .get_available_of_type(ModelType::Classifier, None, AuthOperationOptions::default())
                .await
                .expect("available")
        ),
        vec![AnyModel::Classifier(classifier.clone()).to_value()]
    );
    let result = models
        .classify(classifier, context(), ClassifierOptions::default())
        .await;
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.9 }
    );
}

#[test]
fn exposes_jev_only_through_classifier_catalog_accessors() {
    let jev = get_builtin_classifier_model("typesafe", "jev-latest").expect("jev");
    assert_eq!(jev.api, "typesafe-system-one");
    assert_eq!(jev.provider, "typesafe");
    assert_eq!(jev.context_window, 64000);
    let expected = vec![AnyModel::Classifier(jev.clone()).to_value()];
    assert_eq!(
        values(
            &get_builtin_classifier_models("typesafe")
                .into_iter()
                .map(AnyModel::Classifier)
                .collect::<Vec<_>>()
        ),
        expected
    );
    assert_eq!(values(&get_all_builtin_models("typesafe")), expected);

    let models = builtin_models(CreateModelsOptions::default());
    assert!(models.get_model("typesafe", "jev-latest").is_none());
    assert_eq!(
        models
            .get_model_of_type(ModelType::Classifier, "typesafe", "jev-latest")
            .map(|model| model.to_value()),
        Some(expected[0].clone())
    );
}

async fn routes_jev(provider: &str, id: &str, url: &str, context_window: i64) {
    let models = builtin_models(CreateModelsOptions::default());
    let jev = classifier_of(&models, provider, id);
    assert_eq!(jev.api, "typesafe-system-one");
    assert_eq!(jev.context_window, context_window);
    assert!(models.get_model(provider, id).is_none());

    let (context, state) = if provider == "opencode" {
        (
            context_with_image(),
            json!([
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,aW1hZ2U="}},
                {"text": "yes"},
            ]),
        )
    } else {
        (context(), json!({"text": "yes"}))
    };
    let script =
        json_script(json!({"model": id, "answers": {"approved": {"type": "noul", "noul": 0.8}}}));
    let result = models
        .classify(jev, context, options_with(Some("secret"), &script))
        .await;

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, url);
    assert_eq!(requests[0].body["model"], id);
    assert_eq!(requests[0].body["state"], state);
    if provider == "opencode" {
        assert!(
            !requests[0]
                .headers
                .contains_key("typesafe-danger-zone-images")
        );
    }
    assert_eq!(requests[0].headers["authorization"], "Bearer secret");
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.8 }
    );
}

#[tokio::test]
async fn routes_vercel_ai_gateway_jev_to_its_type_safe_compatible_endpoint() {
    routes_jev(
        "vercel-ai-gateway",
        "typesafe-ai/jev",
        "https://ai-gateway.vercel.sh/typesafe/v1/systemone",
        32000,
    )
    .await;
}

#[tokio::test]
async fn routes_opencode_jev_to_its_type_safe_compatible_endpoint() {
    routes_jev(
        "opencode",
        "jev-1.13",
        "https://opencode.ai/inference/systemone/v1/systemone",
        64000,
    )
    .await;
}

#[tokio::test]
async fn routes_opencode_free_jev_to_its_type_safe_compatible_endpoint() {
    routes_jev(
        "opencode",
        "jev-1.13-free",
        "https://opencode.ai/inference/systemone/v1/systemone",
        64000,
    )
    .await;
}

async fn routes_system_one_images(provider: &str, id: &str, env_var: &'static str, url: &str) {
    let models = builtin_models(CreateModelsOptions {
        auth_context: Some(Arc::new(EnvContext::new(
            move |name: &str| (name == env_var).then(|| "test-key".to_owned()),
            None,
        ))),
        ..Default::default()
    });
    let classifier = classifier_of(&models, provider, id);
    let classifiers = models
        .get_available_of_type(
            ModelType::Classifier,
            Some(provider),
            AuthOperationOptions::default(),
        )
        .await
        .expect("available classifiers");
    assert!(classifiers.iter().any(|model| model.id() == id));
    let chat = models
        .get_available(Some(provider), AuthOperationOptions::default())
        .await
        .expect("available chat models");
    assert!(!chat.is_empty());
    assert!(chat.iter().all(|model| {
        classifiers
            .iter()
            .all(|classifier| classifier.id() != model.id)
    }));

    let script = json_script(json!({"answers": {"approved": {"type": "noul", "noul": 0.8}}}));
    let result = models
        .classify(
            classifier,
            context_with_image(),
            options_with(None, &script),
        )
        .await;

    let requests = script.requests();
    assert_eq!(requests.len(), 1, "{:?}", result.error_message);
    let request = &requests[0];
    assert_eq!(request.url, url);
    assert_eq!(request.headers["authorization"], "Bearer test-key");
    assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
    assert_eq!(request.body["model"], id);
    assert_eq!(
        request.body["state"],
        json!([
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,aW1hZ2U="}},
            {"text": "yes"},
        ])
    );
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(result.answers, approved(0.8));
}

#[tokio::test]
async fn routes_baseten_elephant_to_its_system_one_endpoint_with_images() {
    routes_system_one_images(
        "baseten",
        "decision-models/baseten-elephant-9b-latest",
        "BASETEN_API_KEY",
        "https://inference.baseten.co/v1/systemone",
    )
    .await;
}

#[tokio::test]
async fn routes_opencode_go_jev_to_its_system_one_endpoint_with_images() {
    routes_system_one_images(
        "opencode-go",
        "jev-1.14",
        "OPENCODE_API_KEY",
        "https://opencode.ai/inference/go/systemone/v1/systemone",
    )
    .await;
}

#[tokio::test]
async fn rejects_images_for_classifier_models_without_image_input_before_calling_the_provider() {
    let classifier = test_classifier("test", "text-only");
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let mut options = CreateProviderOptions::new("test", ambient_auth());
    options.models = vec![AnyModel::Classifier(classifier.clone())];
    options.classifiers = Some(IndexMap::from([(
        "test-classifier".to_owned(),
        Arc::new(FnClassifier(move |model: Arc<ClassifierModel>, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            result_for(&model, IndexMap::new())
        })) as Arc<dyn ProviderClassifier>,
    )]));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(create_provider(options).expect("provider"));

    let result = models
        .classify(
            classifier.clone(),
            context_with_image(),
            ClassifierOptions::default(),
        )
        .await;
    let mut empty_images = context();
    empty_images.images = Some(Vec::new());
    let without_images = models
        .classify(classifier, empty_images, ClassifierOptions::default())
        .await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        result.error_message.as_deref(),
        Some("Model test/text-only does not accept image input")
    );
    assert_eq!(without_images.stop_reason, OneShotStopReason::Stop);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

fn decisions_script() -> Arc<Script> {
    json_script(json!({"answers": [{"type": "predicate", "name": "approved", "probability": 0.8}]}))
}

#[tokio::test]
async fn routes_openai_gpt_6_luna_through_the_decisions_api_with_images() {
    let models = builtin_models(CreateModelsOptions::default());
    let luna = classifier_of(&models, "openai", "gpt-6-luna");
    assert_eq!(luna.api, "openai-decisions");
    assert_eq!(
        luna.input,
        vec![
            pixy_ai::types::InputModality::Text,
            pixy_ai::types::InputModality::Image
        ]
    );
    assert_eq!(luna.context_window, 922000);
    assert_eq!(
        models
            .get_model("openai", "gpt-6-luna")
            .expect("chat luna")
            .api,
        "openai-responses"
    );

    let script = decisions_script();
    let result = models
        .classify(
            luna,
            context_with_image(),
            options_with(Some("secret"), &script),
        )
        .await;

    let urls: Vec<String> = script
        .requests()
        .into_iter()
        .map(|request| request.url)
        .collect();
    assert_eq!(urls, vec!["https://api.openai.com/v1/decisions"]);
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.8 }
    );
}

#[tokio::test]
async fn lists_openai_decisions_models_only_for_api_key_credentials() {
    let api_key_store = store_with(
        "openai",
        Credential::ApiKey(ApiKeyCredential {
            key: Some("secret".into()),
            env: None,
        }),
    )
    .await;
    let oauth_store = store_with("openai", oauth(json!({}))).await;

    let with_api_key = builtin_models(CreateModelsOptions {
        credentials: Some(Arc::new(api_key_store)),
        ..Default::default()
    });
    let with_oauth = builtin_models(CreateModelsOptions {
        credentials: Some(Arc::new(oauth_store)),
        ..Default::default()
    });

    let listed = with_api_key
        .get_available_of_type(
            ModelType::Classifier,
            Some("openai"),
            AuthOperationOptions::default(),
        )
        .await
        .expect("api key list");
    assert_eq!(sorted_ids(&listed), vec!["gpt-6-luna"]);
    assert!(
        with_oauth
            .get_available_of_type(
                ModelType::Classifier,
                Some("openai"),
                AuthOperationOptions::default()
            )
            .await
            .expect("oauth list")
            .is_empty()
    );
    assert!(
        with_oauth
            .get_available(Some("openai"), AuthOperationOptions::default())
            .await
            .expect("oauth chat list")
            .iter()
            .any(|model| model.id == "gpt-6-luna")
    );
}

#[tokio::test]
async fn routes_github_copilot_microsoft_decision_1_to_the_accounts_systemone_endpoint() {
    let credentials = store_with(
        "github-copilot",
        copilot_oauth(
            "enterprise",
            json!({"availableModelIds": ["gpt-6-luna"], "availableClassifierModelIds": ["microsoft-decision-1"]}),
        ),
    )
    .await;
    let models = builtin_models(CreateModelsOptions {
        credentials: Some(Arc::new(credentials)),
        ..Default::default()
    });
    let decision = classifier_of(&models, "github-copilot", "microsoft-decision-1");
    assert_eq!(decision.api, "typesafe-system-one");
    assert_eq!(
        decision.base_url,
        "https://api.individual.githubcopilot.com"
    );
    assert_eq!(decision.input, vec![pixy_ai::types::InputModality::Text]);
    assert_eq!(decision.context_window, 32768);
    assert!(
        models
            .get_model("github-copilot", "microsoft-decision-1")
            .is_none()
    );
    let available = models
        .get_available_of_type(
            ModelType::Classifier,
            Some("github-copilot"),
            AuthOperationOptions::default(),
        )
        .await
        .expect("available");
    assert_eq!(
        values(&available),
        vec![AnyModel::Classifier(decision.clone()).to_value()]
    );

    let script = json_script(json!({"answers": {"approved": {"type": "noul", "noul": 0.8}}}));
    let result = models
        .classify(decision, context(), options_with(None, &script))
        .await;

    let requests = script.requests();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.url.as_str())
            .collect::<Vec<_>>(),
        vec!["https://api.enterprise.githubcopilot.com/v1/systemone"]
    );
    assert_eq!(
        requests[0].headers["authorization"],
        "Bearer tid=test;exp=9999999999;proxy-ep=proxy.enterprise.githubcopilot.com;"
    );
    assert!(!requests[0].headers["editor-version"].is_empty());
    assert_eq!(requests[0].headers["copilot-integration-id"], "vscode-chat");
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.8 }
    );
}

#[tokio::test]
async fn routes_github_copilot_gpt_6_luna_decisions_to_the_accounts_decisions_endpoint_with_images()
{
    let credentials = store_with(
        "github-copilot",
        copilot_oauth(
            "business",
            json!({"availableModelIds": ["gpt-6-luna"], "availableClassifierModelIds": ["gpt-6-luna-decisions"]}),
        ),
    )
    .await;
    let models = builtin_models(CreateModelsOptions {
        credentials: Some(Arc::new(credentials)),
        ..Default::default()
    });
    let luna = classifier_of(&models, "github-copilot", "gpt-6-luna-decisions");
    assert_eq!(luna.api, "openai-decisions");
    assert_eq!(
        luna.input,
        vec![
            pixy_ai::types::InputModality::Text,
            pixy_ai::types::InputModality::Image
        ]
    );
    assert_eq!(luna.context_window, 872000);
    let available = models
        .get_available_of_type(
            ModelType::Classifier,
            Some("github-copilot"),
            AuthOperationOptions::default(),
        )
        .await
        .expect("available");
    assert_eq!(
        values(&available),
        vec![AnyModel::Classifier(luna.clone()).to_value()]
    );
    let chat: Vec<String> = models
        .get_available(Some("github-copilot"), AuthOperationOptions::default())
        .await
        .expect("chat available")
        .iter()
        .map(|model| model.id.clone())
        .collect();
    assert_eq!(chat, vec!["gpt-6-luna"]);

    let script = decisions_script();
    let result = models
        .classify(luna, context_with_image(), options_with(None, &script))
        .await;

    let requests = script.requests();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.url.as_str())
            .collect::<Vec<_>>(),
        vec!["https://api.business.githubcopilot.com/v1/decisions"]
    );
    assert_eq!(
        requests[0].headers["authorization"],
        "Bearer tid=test;exp=9999999999;proxy-ep=proxy.business.githubcopilot.com;"
    );
    assert_eq!(requests[0].headers["copilot-integration-id"], "vscode-chat");
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.8 }
    );
}

#[tokio::test]
async fn lists_every_github_copilot_classifier_for_credentials_without_a_recorded_classifier_catalog()
 {
    let credentials = store_with(
        "github-copilot",
        copilot_oauth("individual", json!({"availableModelIds": ["gpt-6-luna"]})),
    )
    .await;
    let models = builtin_models(CreateModelsOptions {
        credentials: Some(Arc::new(credentials)),
        ..Default::default()
    });
    let classifiers = models
        .get_available_of_type(
            ModelType::Classifier,
            Some("github-copilot"),
            AuthOperationOptions::default(),
        )
        .await
        .expect("classifiers");
    assert_eq!(
        sorted_ids(&classifiers),
        vec!["gpt-6-luna-decisions", "microsoft-decision-1"]
    );
    let chat: Vec<String> = models
        .get_available(Some("github-copilot"), AuthOperationOptions::default())
        .await
        .expect("chat available")
        .iter()
        .map(|model| model.id.clone())
        .collect();
    assert_eq!(chat, vec!["gpt-6-luna"]);
}

#[tokio::test]
async fn adds_the_system_one_version_prefix_to_the_github_copilot_catalog_base_url() {
    let models = builtin_models(CreateModelsOptions::default());
    let decision = classifier_of(&models, "github-copilot", "microsoft-decision-1");
    let script = json_script(json!({"answers": {"approved": {"type": "noul", "noul": 0.8}}}));
    models
        .classify(decision, context(), options_with(Some("secret"), &script))
        .await;
    let urls: Vec<String> = script
        .requests()
        .into_iter()
        .map(|request| request.url)
        .collect();
    assert_eq!(
        urls,
        vec!["https://api.individual.githubcopilot.com/v1/systemone"]
    );
}

#[test]
fn routes_open_router_classifier_models_through_the_system_one_api() {
    let models = builtin_models(CreateModelsOptions::default());
    let classifiers = get_builtin_classifier_models("openrouter");
    assert!(!classifiers.is_empty());
    for model in classifiers {
        assert_eq!(model.api, "typesafe-system-one");
        assert_eq!(model.base_url, "https://openrouter.ai/api/v1");
        let compat = model.compat.as_ref().expect("compat");
        assert_eq!(compat["imageInput"], "state-image-urls");
        assert_eq!(compat["sendImageOptInHeader"], false);
        assert!(models.get_model("openrouter", &model.id).is_none());
        assert_eq!(
            models
                .get_model_of_type(ModelType::Classifier, "openrouter", &model.id)
                .map(|found| found.to_value()),
            Some(AnyModel::Classifier(model.clone()).to_value())
        );
    }
}
