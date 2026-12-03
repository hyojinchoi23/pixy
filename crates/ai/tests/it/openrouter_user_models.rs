use crate::fetch::{FetchFn, response};

use std::sync::Arc;

use pixy_ai::{
    auth::types::{ApiKeyCredential, Credential},
    models::RefreshModelsContext,
    providers::openrouter::personalize_openrouter_catalog,
    types::AnyModel,
    utils::http::HttpRequest,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::support::models::model_from;

fn chat_model(id: &str) -> AnyModel {
    AnyModel::Chat(model_from(json!({
        "id": id, "name": id, "api": "openai-completions", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "reasoning": false, "input": ["text"],
        "cost": {"input": 1, "output": 2, "cacheRead": 0.1, "cacheWrite": 0},
        "contextWindow": 200000, "maxTokens": 50000,
    })))
}

fn image_model() -> AnyModel {
    AnyModel::from_value(json!({
        "type": "image", "id": "image", "name": "image", "api": "openrouter-chat-images",
        "provider": "openrouter", "baseUrl": "https://openrouter.ai/api/v1", "input": ["text"],
        "output": ["image"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
    }))
    .expect("image")
}

fn classifier_model() -> AnyModel {
    AnyModel::from_value(json!({
        "type": "classifier", "id": "classifier", "name": "classifier", "api": "typesafe-system-one",
        "provider": "openrouter", "baseUrl": "https://openrouter.ai/api/v1", "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}, "contextWindow": 64000,
    }))
    .expect("classifier")
}

fn refresh_context() -> RefreshModelsContext {
    let mut context = RefreshModelsContext::new(
        CancellationToken::new(),
        Arc::new(|_| Box::pin(async { Ok(true) })),
    );
    context.credential = Some(Credential::ApiKey(ApiKeyCredential {
        key: Some("sk-or-test".into()),
        env: None,
    }));
    context
}

#[tokio::test]
async fn keeps_only_the_keys_chat_models_with_the_keys_limits_and_prices() {
    let data = json!({"data": [
        {"id": "listed", "context_length": 1000000,
         "top_provider": {"context_length": 262144, "max_completion_tokens": 32768},
         "pricing": {"prompt": "0.000003", "completion": "0.000015"}},
        {"id": "no-limits", "context_length": 0,
         "top_provider": {"context_length": null, "max_completion_tokens": null}},
        {"id": "router", "pricing": {"prompt": "-1", "completion": "-1"}},
    ]});
    let fetch = FetchFn(move |request: &HttpRequest| {
        assert_eq!(request.url, "https://openrouter.ai/api/v1/models/user");
        assert_eq!(
            request.headers.get("authorization").map(String::as_str),
            Some("Bearer sk-or-test")
        );
        response(200, data.to_string())
    });
    let catalog = vec![
        chat_model("listed"),
        chat_model("no-limits"),
        chat_model("router"),
        chat_model("blocked"),
        image_model(),
        classifier_model(),
    ];
    let result = personalize_openrouter_catalog(catalog, &refresh_context(), &fetch)
        .await
        .expect("personalized");
    let ids: Vec<&str> = result.iter().map(AnyModel::id).collect();
    assert_eq!(
        ids,
        ["listed", "no-limits", "router", "image", "classifier"]
    );
    let listed = result[0].to_value();
    assert_eq!(listed["contextWindow"], 262144);
    assert_eq!(listed["maxTokens"], 32768);
    assert_eq!(
        listed["cost"],
        json!({"input": 3.0, "output": 15.0, "cacheRead": 0.0, "cacheWrite": 0.0})
    );
    let untouched = result[1].to_value();
    assert_eq!(untouched["contextWindow"], 200000);
    assert_eq!(untouched["maxTokens"], 50000);
    assert_eq!(untouched["cost"], chat_model("x").to_value()["cost"]);
    assert_eq!(
        result[2].to_value()["cost"],
        json!({"input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0})
    );
    assert_eq!(result[3].to_value(), image_model().to_value());
    assert_eq!(result[4].to_value(), classifier_model().to_value());
}

#[tokio::test]
async fn returns_the_catalog_unchanged_when_the_endpoint_rejects_the_key_or_is_missing() {
    for status in [401, 403, 404] {
        let fetch = FetchFn(move |_: &HttpRequest| response(status, ""));
        let catalog = vec![chat_model("a")];
        let result = personalize_openrouter_catalog(catalog.clone(), &refresh_context(), &fetch)
            .await
            .expect("personalized");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].to_value(), catalog[0].to_value(), "{status}");
    }
}
