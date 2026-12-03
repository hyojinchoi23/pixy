use std::sync::Arc;

use pixy_ai::{
    images::generate_images,
    images_api_registry::ImagesApiRegistry,
    models::{CreateModelsOptions, create_models},
    providers::openrouter::openrouter_provider,
    types::{ImageModel, ImagesOptions, OneShotStopReason},
    utils::http::Fetch,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    provider_support::Script,
    support::one_shot::{
        Observed, image_model, images_context, images_options, json_script, status_script,
    },
};

fn flux_model() -> Arc<ImageModel> {
    image_model(json!({
        "id": "black-forest-labs/flux-3-image", "name": "Black Forest Labs: FLUX 3 Image",
        "api": "openrouter-images", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "input": ["text", "image"], "output": ["image"],
        "cost": {"input": 0, "output": 0, "imageOutput": 9.82, "cacheRead": 0, "cacheWrite": 0},
    }))
}

fn text_context(text: &str) -> Value {
    json!({"input": [{"type": "text", "text": text}]})
}

fn options(script: &Arc<Script>) -> ImagesOptions {
    images_options(Some("test"), script.clone() as Arc<dyn Fetch>)
}

async fn generate(context: Value, options: ImagesOptions) -> pixy_ai::types::AssistantImages {
    generate_images(
        &ImagesApiRegistry::with_builtins(),
        flux_model(),
        images_context(context),
        options,
    )
    .await
    .expect("registered api")
}

#[tokio::test]
async fn posts_prompt_options_and_input_references_and_parses_inline_images_and_usage() {
    let script = json_script(json!({
        "created": 1790885807,
        "data": [{"b64_json": "ZmFrZS1wbmc=", "media_type": "image/png"}],
        "usage": {"prompt_tokens": 12, "completion_tokens": 4175, "total_tokens": 4187, "cost": 0.041},
    }));
    let mut options = options(&script);
    options.aspect_ratio = Some("16:9".into());
    options.size = Some("2K".into());
    options.stream.hooks = Some(Arc::new(Observed {
        replacement: Some(json!({"provider": {"data_collection": "deny"}})),
        ..Default::default()
    }));

    let output = generate(
        json!({"input": [
            {"type": "text", "text": "Generate a dog"},
            {"type": "image", "mimeType": "image/jpeg", "data": "/9j/4AAQ"},
        ]}),
        options,
    )
    .await;

    assert_eq!(output.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        serde_json::to_value(&output.output).expect("output"),
        json!([{"type": "image", "mimeType": "image/png", "data": "ZmFrZS1wbmc="}])
    );
    let usage = output.usage.expect("usage");
    assert_eq!(
        (usage.input, usage.output, usage.total_tokens),
        (12, 4175, 4187)
    );
    assert_eq!(usage.cost.total, 0.041);
    assert_eq!(usage.cost.total_from_provider, Some(true));
    assert!(usage.image_output.is_none());
    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://openrouter.ai/api/v1/images");
    assert_eq!(
        requests[0].body,
        json!({
            "model": "black-forest-labs/flux-3-image",
            "prompt": "Generate a dog",
            "response_format": "b64_json",
            "aspect_ratio": "16:9",
            "resolution": "2K",
            "input_references": [{
                "type": "image_url",
                "image_url": {"url": "data:image/jpeg;base64,/9j/4AAQ"},
            }],
            "provider": {"data_collection": "deny"},
        })
    );
}

#[tokio::test]
async fn passes_through_abort_signal_and_returns_aborted_result() {
    let script = json_script(json!({"data": []}));
    let mut options = options(&script);
    let signal = CancellationToken::new();
    signal.cancel();
    options.stream.signal = Some(signal);

    let output = generate(text_context("Generate a dog"), options).await;

    assert_eq!(output.stop_reason, OneShotStopReason::Aborted);
    assert_eq!(output.error_message.as_deref(), Some("Request aborted"));
}

#[tokio::test]
async fn returns_stop_reason_error_on_http_failure_empty_data_and_a_missing_media_type() {
    let failing = status_script(
        500,
        json!({"error": {"message": "Resolution not supported"}}).to_string(),
        &[("content-type", "application/json")],
    );
    let http_fail = generate(text_context("A compass"), options(&failing)).await;
    assert_eq!(http_fail.stop_reason, OneShotStopReason::Error);
    let message = http_fail.error_message.expect("message");
    assert!(message.contains("500"));
    assert!(message.contains("Resolution not supported"));
    assert_eq!(failing.requests().len(), 1);

    let empty = json_script(json!({"data": []}));
    let empty_data = generate(text_context("A compass"), options(&empty)).await;
    assert_eq!(empty_data.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        empty_data.error_message.as_deref(),
        Some("Provider returned no images")
    );

    let untyped = json_script(json!({
        "created": 1,
        "data": [{"b64_json": "ZmFrZS1wbmc=", "media_type": "image/png"}, {"b64_json": "ZmFrZS1wbmc="}],
    }));
    let missing_media_type = generate(text_context("A compass"), options(&untyped)).await;
    assert_eq!(missing_media_type.stop_reason, OneShotStopReason::Error);
    assert!(missing_media_type.output.is_empty());
    assert_eq!(
        missing_media_type.error_message.as_deref(),
        Some("Provider returned an image without a media type")
    );
}

#[tokio::test]
async fn uses_fetch_for_image_generation() {
    let script = json_script(json!({"data": []}));
    let registry = ImagesApiRegistry::with_builtins();
    for api in ["openrouter-chat-images", "openrouter-images"] {
        let model = image_model(json!({
            "id": "image", "api": api, "provider": "openrouter",
            "baseUrl": "https://openrouter.ai/api/v1", "output": ["image"],
        }));
        let mut options = options(&script);
        options.max_retries = Some(0);

        generate_images(
            &registry,
            model,
            images_context(text_context("draw")),
            options,
        )
        .await
        .expect("registered api");
    }

    let urls: Vec<String> = script
        .requests()
        .into_iter()
        .map(|request| request.url)
        .collect();
    assert_eq!(
        urls,
        [
            "https://openrouter.ai/api/v1/chat/completions",
            "https://openrouter.ai/api/v1/images"
        ]
    );
}

#[tokio::test]
async fn routes_open_router_image_models_by_api_through_the_provider() {
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(openrouter_provider(std::sync::Arc::new(
        pixy_ai::auth::context::EmptyAuthContext,
    )));
    let script = json_script(json!({
        "data": [{"b64_json": "ZmFrZS1wbmc=", "media_type": "image/png"}],
    }));

    let routed = models
        .generate_images(
            flux_model(),
            images_context(text_context("draw")),
            options(&script),
        )
        .await;
    let unrouted = models
        .generate_images(
            image_model(json!({
                "id": "image", "api": "pi-image", "provider": "openrouter",
                "baseUrl": "https://openrouter.ai/api/v1",
            })),
            images_context(text_context("draw")),
            options(&script),
        )
        .await;

    assert_eq!(routed.stop_reason, OneShotStopReason::Stop);
    assert_eq!(script.requests().len(), 1);
    assert_eq!(unrouted.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        unrouted.error_message.as_deref(),
        Some("Provider openrouter has no image generation implementation for \"pi-image\"")
    );
}
