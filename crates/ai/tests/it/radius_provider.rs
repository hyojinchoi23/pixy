use crate::fetch::{FetchFn, response};

use std::sync::Arc;

use crate::provider_support::{Reply, Script};
use pixy_ai::{
    auth::{
        credential_store::InMemoryCredentialStore,
        types::{ApiKeyCredential, AuthOperationOptions, Credential, CredentialStore},
    },
    models::{CreateModelsOptions, ModelsRefreshOptions, create_models},
    models_store::{InMemoryModelsStore, ModelsStore, ModelsStoreEntry},
    providers::{
        radius::{RadiusProviderOptions, radius_provider},
        radius_config::{
            get_radius_all_models_from_config, get_radius_models_from_config,
            sanitize_radius_gateway_config,
        },
    },
    types::ModelType,
    types::{AnyModel, ClassifierOptions, ImagesOptions, OneShotStopReason},
    utils::http::{Fetch, HttpRequest},
};
use serde_json::{Value, json};

fn radius_config() -> Value {
    json!({
        "baseUrl": "https://radius.example/v1",
        "models": [
            {
                "id": "balanced", "name": "Fresh Balanced", "reasoning": true, "input": ["text"],
                "cost": {"input": 1, "output": 2, "cacheRead": 0.1, "cacheWrite": 0},
                "contextWindow": 424242, "maxTokens": 32000,
            },
            {
                "id": "organization-only", "name": "Organization Only", "reasoning": false,
                "input": ["text"],
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": 128000, "maxTokens": 16000,
            },
        ],
    })
}

fn gateway_script(config: Value, route: &'static str, reply: Value) -> Arc<Script> {
    let config = config.to_string();
    let reply = reply.to_string();
    Script::new(move |_, request| {
        if request.url.ends_with("/v1/config") {
            Reply::with_status(200, config.clone())
        } else if request.url == route {
            assert_eq!(request.headers["authorization"], "Bearer radius-key");
            Reply::with_status(200, reply.clone())
        } else {
            panic!("Unexpected fetch: {}", request.url)
        }
    })
}

fn fetch_serving(config: Value) -> Arc<dyn Fetch> {
    Arc::new(FetchFn(move |request: &HttpRequest| {
        assert!(request.url.ends_with("/v1/config"), "{}", request.url);
        response(200, config.to_string())
    }))
}

fn provider_with(config: Value) -> Arc<dyn pixy_ai::models::Provider> {
    radius_provider(RadiusProviderOptions {
        fetch: Some(fetch_serving(config)),
        ..Default::default()
    })
}

async fn keyed_credentials() -> Arc<InMemoryCredentialStore> {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    credentials
        .modify(
            "radius",
            Box::new(|_| {
                Box::pin(async {
                    Ok(Some(Credential::ApiKey(ApiKeyCredential {
                        key: Some("radius-key".into()),
                        env: None,
                    })))
                })
            }),
            AuthOperationOptions::default(),
        )
        .await
        .expect("credential");
    credentials
}

fn chat_ids(models: &pixy_ai::models::Models, provider: &str) -> Vec<String> {
    models
        .get_models(Some(provider))
        .iter()
        .map(|model| model.id.clone())
        .collect()
}

fn refresh_radius() -> ModelsRefreshOptions {
    ModelsRefreshOptions {
        providers: Some(vec!["radius".into()]),
        ..Default::default()
    }
}

#[test]
fn ships_a_static_public_catalog_for_the_default_gateway() {
    let provider = radius_provider(Default::default());
    let models = provider.get_models().expect("models");
    assert!(!models.is_empty());
    assert!(models.iter().any(|model| {
        model.id == "balanced" && model.provider == "radius" && model.api == "pi-messages"
    }));
}

#[test]
fn does_not_apply_the_public_radius_catalog_to_custom_gateways() {
    let provider = radius_provider(RadiusProviderOptions {
        id: Some("radius-dev".into()),
        gateway: Some("http://localhost:8788".into()),
        ..Default::default()
    });
    assert!(provider.get_models().expect("models").is_empty());
}

#[tokio::test]
async fn replaces_the_static_public_catalog_with_refreshed_models() {
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(keyed_credentials().await),
        ..Default::default()
    });
    models.set_provider(provider_with(radius_config()));
    let result = models.refresh(refresh_radius()).await;
    assert!(result.errors.is_empty());
    let balanced = models.get_model("radius", "balanced").expect("balanced");
    assert_eq!(balanced.name, "Fresh Balanced");
    assert_eq!(balanced.base_url, "https://radius.example/v1");
    assert_eq!(balanced.context_window, 424242);
    assert!(models.get_model("radius", "organization-only").is_some());
    assert_eq!(
        chat_ids(&models, "radius"),
        ["balanced", "organization-only"]
    );
}

#[tokio::test]
async fn replaces_the_static_public_catalog_with_a_cached_catalog_without_network_access() {
    let store = Arc::new(InMemoryModelsStore::default());
    let config = sanitize_radius_gateway_config(&radius_config()).expect("config");
    store
        .write(
            "radius",
            ModelsStoreEntry {
                models: get_radius_models_from_config("radius", &config)
                    .iter()
                    .map(pixy_ai::types::AnyModel::to_value)
                    .collect(),
                checked_at: Some(0.0),
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .expect("write");
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store),
        ..Default::default()
    });
    models.set_provider(radius_provider(Default::default()));
    models
        .refresh(ModelsRefreshOptions {
            allow_network: Some(false),
            ..refresh_radius()
        })
        .await;
    assert_eq!(
        models
            .get_model("radius", "balanced")
            .expect("balanced")
            .name,
        "Fresh Balanced"
    );
    assert!(models.get_model("radius", "organization-only").is_some());
    assert_eq!(
        chat_ids(&models, "radius"),
        ["balanced", "organization-only"]
    );
}

#[tokio::test]
async fn exposes_no_models_when_the_organization_disabled_all_of_them() {
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(keyed_credentials().await),
        ..Default::default()
    });
    models.set_provider(provider_with(
        json!({"baseUrl": "https://radius.example/v1", "models": []}),
    ));
    let result = models.refresh(refresh_radius()).await;
    assert!(result.errors.is_empty());
    assert!(models.get_models(Some("radius")).is_empty());
}

#[tokio::test]
async fn exposes_classifier_models_from_config_without_listing_them_in_get_models() {
    let mut config = radius_config();
    config["decision"] = json!([{
        "id": "jev-latest", "name": "TypeSafe: Jev Latest", "input": ["text"],
        "cost": {"input": 0.1, "output": 0.2, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 262144,
    }]);
    let store = Arc::new(InMemoryModelsStore::default());
    let credentials = keyed_credentials().await;
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        models_store: Some(store.clone()),
        ..Default::default()
    });
    let gateway = gateway_script(
        config.clone(),
        "https://radius.example/v1/decision",
        json!({
            "answers": {"approved": {"type": "bool", "probability": 0.91}},
            "usage": {"input": 50, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 51,
                "cost": {"input": 0.00001, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.00001}},
        }),
    );
    models.set_provider(radius_provider(RadiusProviderOptions {
        fetch: Some(gateway.clone() as Arc<dyn Fetch>),
        ..Default::default()
    }));
    models.refresh(refresh_radius()).await;
    assert_eq!(
        chat_ids(&models, "radius"),
        ["balanced", "organization-only"]
    );
    let classifier = models
        .get_model_of_type(ModelType::Classifier, "radius", "jev-latest")
        .expect("classifier");
    let value = classifier.to_value();
    assert_eq!(value["type"], "classifier");
    assert_eq!(value["api"], "pi-decision");
    assert_eq!(value["provider"], "radius");
    assert_eq!(value["baseUrl"], "https://radius.example/v1");
    assert_eq!(value["contextWindow"], 262144);

    let AnyModel::Classifier(classifier_model) = classifier else {
        panic!("classifier model");
    };
    let mut options = ClassifierOptions::default();
    options.stream.fetch = Some(gateway.clone() as Arc<dyn Fetch>);
    let classified = models
        .classify(
            classifier_model,
            serde_json::from_value(json!({
                "state": {"ok": true},
                "questions": {"approved": {"type": "bool", "instructions": "Approved?",
                    "criteria": {"true": "yes", "false": "no"}}},
            }))
            .expect("context"),
            options,
        )
        .await;
    assert_eq!(classified.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        classified.answers["approved"],
        pixy_ai::types::ClassifierAnswer::Bool { probability: 0.91 }
    );
    assert_eq!(gateway.requests().len(), 2);

    let mut cached = create_models(CreateModelsOptions {
        credentials: Some(credentials),
        models_store: Some(store),
        ..Default::default()
    });
    cached.set_provider(radius_provider(Default::default()));
    cached
        .refresh(ModelsRefreshOptions {
            allow_network: Some(false),
            ..refresh_radius()
        })
        .await;
    let expected = get_radius_all_models_from_config(
        "radius",
        &sanitize_radius_gateway_config(&config).expect("config"),
    )
    .into_iter()
    .find(|model| model.id() == "jev-latest")
    .expect("expected");
    assert_eq!(
        cached
            .get_model_of_type(ModelType::Classifier, "radius", "jev-latest")
            .expect("cached")
            .to_value(),
        expected.to_value()
    );
}

#[tokio::test]
async fn exposes_image_models_from_config_without_listing_them_in_get_models() {
    let mut config = radius_config();
    config["images"] = json!([{
        "id": "nano-banana", "name": "Nano Banana", "input": ["text", "image"],
        "output": ["image", "text"],
        "cost": {"input": 0.3, "output": 2.5, "cacheRead": 0.03, "cacheWrite": 0.083333},
    }]);
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(keyed_credentials().await),
        ..Default::default()
    });
    let gateway = gateway_script(
        config,
        "https://radius.example/v1/image",
        json!({
            "output": [{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}],
            "usage": {"input": 12, "output": 1290, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 1302,
                "cost": {"input": 0.000004, "output": 0.003225, "cacheRead": 0, "cacheWrite": 0,
                    "total": 0.003229, "totalFromProvider": true}},
            "responseId": "gen-img-radius-1",
        }),
    );
    models.set_provider(radius_provider(RadiusProviderOptions {
        fetch: Some(gateway.clone() as Arc<dyn Fetch>),
        ..Default::default()
    }));
    models.refresh(refresh_radius()).await;
    assert_eq!(
        chat_ids(&models, "radius"),
        ["balanced", "organization-only"]
    );
    let image_model = models
        .get_model_of_type(ModelType::Image, "radius", "nano-banana")
        .expect("image");
    let image = image_model.to_value();
    assert_eq!(image["type"], "image");
    assert_eq!(image["api"], "pi-image");
    assert_eq!(image["provider"], "radius");
    assert_eq!(image["baseUrl"], "https://radius.example/v1");
    assert_eq!(image["input"], json!(["text", "image"]));
    assert_eq!(image["output"], json!(["image", "text"]));

    let AnyModel::Image(image_model) = image_model else {
        panic!("image model");
    };
    let mut options = ImagesOptions::default();
    options.stream.fetch = Some(gateway.clone() as Arc<dyn Fetch>);
    let generated = models
        .generate_images(
            image_model,
            serde_json::from_value(json!({"input": [{"type": "text", "text": "A fox"}]}))
                .expect("context"),
            options,
        )
        .await;
    assert_eq!(generated.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        serde_json::to_value(&generated.output).expect("output"),
        json!([{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}])
    );
    assert_eq!(generated.response_id.as_deref(), Some("gen-img-radius-1"));
    assert_eq!(gateway.requests().len(), 2);
}

#[tokio::test]
async fn skips_image_models_whose_output_omits_image_and_filters_unknown_modalities() {
    let mut config = radius_config();
    config["images"] = json!([
        {"id": "text-only-bad", "name": "Not An Image Model", "input": ["text"], "output": ["text"],
         "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}},
        {"id": "valid-with-extra", "name": "Valid Image Model", "input": ["text", "audio", "image"],
         "output": ["image", "video", "text"],
         "cost": {"input": 0.3, "output": 2.5, "cacheRead": 0, "cacheWrite": 0}},
    ]);
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(keyed_credentials().await),
        ..Default::default()
    });
    models.set_provider(provider_with(config));
    models.refresh(refresh_radius()).await;
    assert!(
        models
            .get_model_of_type(ModelType::Image, "radius", "text-only-bad")
            .is_none()
    );
    let valid = models
        .get_model_of_type(ModelType::Image, "radius", "valid-with-extra")
        .expect("valid")
        .to_value();
    assert_eq!(valid["input"], json!(["text", "image"]));
    assert_eq!(valid["output"], json!(["image", "text"]));
}
