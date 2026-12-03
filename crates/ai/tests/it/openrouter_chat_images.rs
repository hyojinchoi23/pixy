use std::sync::Arc;

use pixy_ai::{
    images::generate_images,
    images_api_registry::ImagesApiRegistry,
    types::{ImageModel, ImagesOptions, OneShotStopReason},
    utils::http::Fetch,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    provider_support::Script,
    support::one_shot::{image_model, images_context, images_options, json_script, status_script},
};

fn default_response() -> Value {
    json!({
        "id": "img-1",
        "usage": {"prompt_tokens": 12, "completion_tokens": 34, "prompt_tokens_details": {"cached_tokens": 0}},
        "choices": [{"finish_reason": "stop", "message": {
            "content": "Here is your image.",
            "images": [{"image_url": "data:image/png;base64,ZmFrZS1wbmc="}],
        }}],
    })
}

fn model(id: &str, output: Value, cost: Value) -> Arc<ImageModel> {
    image_model(json!({
        "id": id, "name": id, "api": "openrouter-chat-images", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "input": ["text", "image"],
        "output": output, "cost": cost,
    }))
}

fn cheap() -> Value {
    json!({"input": 0.015, "output": 0.03, "cacheRead": 0, "cacheWrite": 0})
}

fn text_context(text: &str) -> Value {
    json!({"input": [{"type": "text", "text": text}]})
}

fn options(script: &Arc<Script>) -> ImagesOptions {
    images_options(Some("test"), script.clone() as Arc<dyn Fetch>)
}

async fn generate(
    model: Arc<ImageModel>,
    context: Value,
    options: ImagesOptions,
) -> pixy_ai::types::AssistantImages {
    generate_images(
        &ImagesApiRegistry::with_builtins(),
        model,
        images_context(context),
        options,
    )
    .await
    .expect("registered api")
}

#[tokio::test]
async fn returns_text_plus_images_in_final_output() {
    let script = json_script(default_response());
    let model = image_model(json!({
        "id": "google/gemini-3.1-flash-image-preview", "name": "Gemini 3.1 Flash Image Preview",
        "api": "openrouter-chat-images", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "input": ["text", "image"],
        "output": ["text", "image"], "cost": cheap(),
        "headers": {"HTTP-Referer": "https://example.com"},
    }));

    let output = generate(model, text_context("Generate a dog"), options(&script)).await;

    assert_eq!(output.stop_reason, OneShotStopReason::Stop);
    assert_eq!(output.response_id.as_deref(), Some("img-1"));
    let wire = serde_json::to_value(&output.output).expect("output");
    assert_eq!(
        wire[0],
        json!({"type": "text", "text": "Here is your image."})
    );
    assert_eq!(
        wire[1],
        json!({"type": "image", "mimeType": "image/png", "data": "ZmFrZS1wbmc="})
    );
    let request = &script.requests()[0];
    assert_eq!(request.url, "https://openrouter.ai/api/v1/chat/completions");
    assert_eq!(request.headers["http-referer"], "https://example.com");
    assert_eq!(request.body["stream"], false);
    assert_eq!(request.body["modalities"], json!(["image", "text"]));
    assert_eq!(
        request.body["messages"][0]["content"][0],
        json!({"type": "text", "text": "Generate a dog"})
    );
}

#[tokio::test]
async fn passes_through_abort_signal_and_returns_aborted_result() {
    let script = json_script(default_response());
    let mut options = options(&script);
    let signal = CancellationToken::new();
    signal.cancel();
    options.stream.signal = Some(signal);

    let output = generate(
        model(
            "google/gemini-3.1-flash-image-preview",
            json!(["image", "text"]),
            cheap(),
        ),
        text_context("Generate a dog"),
        options,
    )
    .await;

    assert_eq!(output.stop_reason, OneShotStopReason::Aborted);
    assert_eq!(output.error_message.as_deref(), Some("Request aborted"));
}

#[tokio::test]
async fn generate_images_resolves_the_final_assistant_images_result() {
    let script = json_script(default_response());

    let output = generate(
        model("black-forest-labs/flux.2-pro", json!(["image"]), cheap()),
        text_context("Generate a dog"),
        options(&script),
    )
    .await;

    assert!(
        output
            .output
            .iter()
            .any(|item| matches!(item, pixy_ai::types::InputContent::Image(_)))
    );
    let body = &script.requests()[0].body;
    assert_eq!(body["modalities"], json!(["image"]));
    assert!(body.get("image_config").is_none());
}

#[tokio::test]
async fn maps_aspect_ratio_and_size_options_to_openrouter_image_config() {
    let script = json_script(default_response());
    let mut options = options(&script);
    options.aspect_ratio = Some("16:9".into());
    options.size = Some("2K".into());

    let output = generate(
        model(
            "google/gemini-2.5-flash-image",
            json!(["image", "text"]),
            json!({"input": 0.3, "output": 2.5, "cacheRead": 0.03, "cacheWrite": 0.083333}),
        ),
        text_context("A landscape"),
        options,
    )
    .await;

    assert_eq!(output.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        script.requests()[0].body["image_config"],
        json!({"aspect_ratio": "16:9", "image_size": "2K"})
    );
}

fn gpt_image() -> Arc<ImageModel> {
    model(
        "openai/gpt-5-image",
        json!(["image", "text"]),
        json!({"input": 10, "output": 10, "cacheRead": 1.25, "cacheWrite": 0}),
    )
}

#[tokio::test]
async fn returns_stop_reason_error_and_preserves_reported_zero_cost_on_open_router_finish_reason_error()
 {
    let script = json_script(json!({
        "id": "gen-err-1",
        "usage": {"prompt_tokens": 12, "completion_tokens": 556, "cost": 0, "is_byok": false,
            "cost_details": {"upstream_inference_cost": 0.00568,
                "upstream_inference_prompt_cost": 0.00012, "upstream_inference_completions_cost": 0.00556}},
        "choices": [{"finish_reason": "error", "native_finish_reason": null,
            "message": {"role": "assistant", "content": null}}],
    }));

    let output = generate(
        gpt_image(),
        text_context("A compass rose"),
        options(&script),
    )
    .await;

    assert_eq!(output.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        output.error_message.as_deref(),
        Some("Provider finish_reason: error")
    );
    assert!(output.output.is_empty());
    assert_eq!(output.response_id.as_deref(), Some("gen-err-1"));
    let usage = output.usage.expect("usage");
    assert_eq!(usage.cost.total, 0.0);
    assert_eq!(usage.cost.total_from_provider, Some(true));
}

#[tokio::test]
async fn returns_stop_reason_error_when_open_router_returns_no_choices_or_a_choice_error() {
    let empty = generate(
        gpt_image(),
        text_context("A compass rose"),
        options(&json_script(
            json!({"id": "gen-empty", "error": {"message": null, "code": null}, "choices": []}),
        )),
    )
    .await;
    assert_eq!(empty.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        empty.error_message.as_deref(),
        Some("Provider returned no choices")
    );

    let fallback = generate(
        gpt_image(),
        text_context("A compass rose"),
        options(&json_script(json!({
            "id": "gen-choice-err",
            "error": {"code": 503, "message": "Top-level error"},
            "choices": [{"finish_reason": "error", "error": {"message": "   ", "code": ""},
                "message": {"role": "assistant", "content": null}}],
        }))),
    )
    .await;
    assert_eq!(fallback.stop_reason, OneShotStopReason::Error);
    assert_eq!(fallback.error_message.as_deref(), Some("Top-level error"));

    let native = generate(
        gpt_image(),
        text_context("A compass rose"),
        options(&json_script(json!({
            "id": "gen-native-reason",
            "choices": [{"finish_reason": "error", "native_finish_reason": "IMAGE_SAFETY",
                "message": {"role": "assistant", "content": null}}],
        }))),
    )
    .await;
    assert_eq!(native.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        native.error_message.as_deref(),
        Some("Provider finish_reason: error (native_finish_reason: IMAGE_SAFETY)")
    );
}

#[tokio::test]
async fn applies_open_router_reported_usage_cost_on_successful_image_generation() {
    let script = json_script(json!({
        "id": "gen-ok-1",
        "usage": {"prompt_tokens": 15, "completion_tokens": 1290, "cost": 0.042, "is_byok": false, "cost_details": null},
        "choices": [{"finish_reason": "stop", "message": {
            "content": null, "images": [{"image_url": "data:image/png;base64,ZmFrZS1wbmc="}]}}],
    }));

    let output = generate(
        model(
            "google/gemini-2.5-flash-image",
            json!(["image", "text"]),
            json!({"input": 0.3, "output": 2.5, "cacheRead": 0.03, "cacheWrite": 0.083333}),
        ),
        text_context("A compass rose"),
        options(&script),
    )
    .await;

    assert_eq!(output.stop_reason, OneShotStopReason::Stop);
    let usage = output.usage.expect("usage");
    assert_eq!(usage.cost.total, 0.042);
    assert_eq!(usage.cost.total_from_provider, Some(true));
    assert_eq!(usage.reasoning, Some(0));
    assert_eq!(usage.image_output, None);
}

#[tokio::test]
async fn reports_reasoning_and_image_tokens_as_subsets_of_output_tokens() {
    let script = json_script(json!({
        "id": "gen-reasoning-1",
        "usage": {"prompt_tokens": 15, "completion_tokens": 2290,
            "completion_tokens_details": {"reasoning_tokens": 1000, "image_tokens": 1120}},
        "choices": [{"finish_reason": "stop", "message": {
            "content": null, "images": [{"image_url": "data:image/png;base64,ZmFrZS1wbmc="}]}}],
    }));

    let output = generate(
        model(
            "google/gemini-3-pro-image",
            json!(["image", "text"]),
            json!({"input": 2, "output": 12, "imageOutput": 120, "cacheRead": 0.2, "cacheWrite": 0.375}),
        ),
        text_context("A compass rose"),
        options(&script),
    )
    .await;

    let usage = output.usage.expect("usage");
    assert_eq!(usage.output, 2290);
    assert_eq!(usage.reasoning, Some(1000));
    assert_eq!(usage.image_output, Some(1120));
    assert!((usage.cost.output - (1120.0 * 120.0 + 1170.0 * 12.0) / 1_000_000.0).abs() < 1e-9);
    assert_eq!(usage.cost.total_from_provider, Some(false));
}

#[tokio::test]
async fn does_not_retry_failed_requests_when_max_retries_is_omitted() {
    let script = status_script(
        500,
        json!({"error": {"message": "Upstream error"}}).to_string(),
        &[("content-type", "application/json")],
    );

    let output = generate(
        model(
            "google/gemini-2.5-flash-image",
            json!(["image", "text"]),
            json!({"input": 0.3, "output": 2.5, "cacheRead": 0.03, "cacheWrite": 0.083333}),
        ),
        text_context("A compass rose"),
        options(&script),
    )
    .await;

    assert_eq!(output.stop_reason, OneShotStopReason::Error);
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn reports_an_unregistered_images_api_as_an_error() {
    let unknown = image_model(json!({"id": "x", "api": "unknown-images"}));
    let script = json_script(default_response());

    let result = generate_images(
        &ImagesApiRegistry::with_builtins(),
        unknown,
        images_context(text_context("x")),
        options(&script),
    )
    .await;

    assert_eq!(
        result.expect_err("error").message,
        "No API provider registered for api: unknown-images"
    );
}
