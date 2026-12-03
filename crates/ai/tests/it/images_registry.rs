use pixy_ai::{
    images::generate_images,
    images_api_registry::{ImagesApiProvider, ImagesApiRegistry},
};
use serde_json::json;

use crate::support::one_shot::{image_model, images_context};

#[test]
fn registers_the_built_in_open_router_image_apis() {
    let registry = ImagesApiRegistry::with_builtins();
    for api in ["openrouter-chat-images", "openrouter-images"] {
        assert_eq!(
            registry.get(api).map(|provider| provider.api.as_str()),
            Some(api)
        );
        assert_eq!(registry.source_id(api), None);
    }
    assert!(registry.get("unknown-images").is_none());
}

#[test]
fn replaces_a_registered_api_and_keeps_its_source_id() {
    let mut registry = ImagesApiRegistry::with_builtins();
    let existing: ImagesApiProvider = registry.get("openrouter-images").expect("built in").clone();
    registry.register(existing, Some("extension".into()));
    assert_eq!(registry.source_id("openrouter-images"), Some("extension"));
    assert_eq!(registry.source_id("openrouter-chat-images"), None);
}

#[tokio::test]
async fn rejects_an_api_without_a_registered_provider() {
    let model = image_model(json!({
        "id": "image", "api": "unknown-images", "provider": "test",
        "baseUrl": "https://example.test/v1", "output": ["image"],
    }));
    let error = generate_images(
        &ImagesApiRegistry::with_builtins(),
        model,
        images_context(json!({"input": [{"type": "text", "text": "draw"}]})),
        Default::default(),
    )
    .await
    .expect_err("unregistered api");
    assert!(
        error
            .message
            .contains("No API provider registered for api: unknown-images")
    );
}
