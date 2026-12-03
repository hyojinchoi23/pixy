use std::sync::Arc;

use pixy_ai::{
    api::pi_image::generate_images,
    types::{ImageModel, OneShotStopReason, StreamHooks},
    utils::http::Fetch,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::support::one_shot::{
    BrokenBody, Observed, image_model, images_context, images_options, json_script, plain_numbers,
    status_script,
};

fn model() -> Arc<ImageModel> {
    image_model(json!({
        "id": "nano-banana", "name": "Nano Banana", "api": "pi-image", "provider": "radius",
        "baseUrl": "https://radius.example/v1", "input": ["text", "image"],
        "output": ["image", "text"],
        "cost": {"input": 0.3, "output": 2.5, "cacheRead": 0.03, "cacheWrite": 0.083333},
    }))
}

fn context_value() -> Value {
    json!({"input": [{"type": "text", "text": "A red fox in the snow"}]})
}

fn options(script: &Arc<crate::provider_support::Script>) -> pixy_ai::types::ImagesOptions {
    images_options(Some("radius-key"), script.clone() as Arc<dyn Fetch>)
}

#[tokio::test]
async fn posts_canonical_context_and_options_and_returns_output_blocks_with_authoritative_cost() {
    let script = json_script(json!({
        "output": [
            {"type": "text", "text": "Here is your fox."},
            {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"},
        ],
        "usage": {"input": 15, "output": 1290, "cacheRead": 0, "cacheWrite": 0, "reasoning": 200,
            "imageOutput": 1000, "totalTokens": 1305,
            "cost": {"input": 0.0000045, "output": 0.003225, "cacheRead": 0, "cacheWrite": 0,
                "total": 0.0032295, "totalFromProvider": true}},
        "responseId": "gen-img-1",
    }));
    let mut options = options(&script);
    options.aspect_ratio = Some("16:9".into());
    options.size = Some("2K".into());
    options.stream.session_id = Some("sess-1".into());
    options.metadata = Some(
        json!({"tag": "demo"})
            .as_object()
            .cloned()
            .expect("metadata"),
    );

    let result = generate_images(model(), images_context(context_value()), options).await;

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://radius.example/v1/image");
    assert_eq!(requests[0].method, "POST");
    assert_eq!(
        requests[0].body,
        json!({
            "model": "nano-banana",
            "context": context_value(),
            "options": {"aspectRatio": "16:9", "size": "2K", "sessionId": "sess-1", "metadata": {"tag": "demo"}},
        })
    );
    let wire = plain_numbers(serde_json::to_value(&result).expect("result"));
    assert_eq!(wire["api"], "pi-image");
    assert_eq!(wire["provider"], "radius");
    assert_eq!(wire["model"], "nano-banana");
    assert_eq!(wire["stopReason"], "stop");
    assert_eq!(
        wire["output"],
        json!([
            {"type": "text", "text": "Here is your fox."},
            {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"},
        ])
    );
    assert_eq!(wire["usage"]["input"], 15);
    assert_eq!(wire["usage"]["output"], 1290);
    assert_eq!(wire["usage"]["reasoning"], 200);
    assert_eq!(wire["usage"]["imageOutput"], 1000);
    assert_eq!(wire["usage"]["totalTokens"], 1305);
    assert_eq!(wire["usage"]["cost"]["total"], 0.0032295);
    assert_eq!(wire["usage"]["cost"]["totalFromProvider"], true);
    assert_eq!(wire["responseId"], "gen-img-1");
}

#[tokio::test]
async fn calculates_cost_from_model_pricing_when_usage_omits_cost() {
    let script = json_script(json!({
        "output": [{"type": "image", "data": "AAAA", "mimeType": "image/png"}],
        "usage": {"input": 1000, "output": 2000, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 3000},
    }));

    let result = generate_images(model(), images_context(context_value()), options(&script)).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    let usage = result.usage.expect("usage");
    assert!((usage.cost.input - 0.0003).abs() < 1e-9);
    assert!((usage.cost.output - 0.005).abs() < 1e-9);
    assert!((usage.cost.total - 0.0053).abs() < 1e-9);
    assert!(usage.reasoning.is_none());
    assert!(usage.image_output.is_none());
}

#[tokio::test]
async fn accepts_provider_reported_cost_without_token_counts() {
    let script = json_script(json!({
        "output": [{"type": "image", "data": "AAAA", "mimeType": "image/png"}],
        "usage": {"cost": {"input": 0, "output": 0.04, "cacheRead": 0, "cacheWrite": 0,
            "total": 0.04, "totalFromProvider": true}},
    }));

    let result = generate_images(model(), images_context(context_value()), options(&script)).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    let cost = result.usage.expect("usage").cost;
    assert_eq!(cost.total, 0.04);
    assert_eq!(cost.total_from_provider, Some(true));
}

#[tokio::test]
async fn returns_an_error_result_when_the_backend_responds_with_an_error_envelope() {
    let script = status_script(
        402,
        json!({"error": {"message": "Insufficient credits", "code": "insufficient_credits"}})
            .to_string(),
        &[("content-type", "application/json")],
    );
    let mut options = options(&script);
    options.max_retries = Some(0);

    let result = generate_images(model(), images_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(result.output.is_empty());
    assert!(
        result
            .error_message
            .expect("message")
            .contains("Insufficient credits")
    );
}

#[tokio::test]
async fn reports_an_error_response_to_the_response_hook_even_when_its_body_fails() {
    let fetch = Arc::new(BrokenBody {
        status: 503,
        headers: [("retry-after".to_owned(), "7".to_owned())].into(),
    });
    let observed = Arc::new(Observed::default());
    let mut options = images_options(Some("radius-key"), fetch as Arc<dyn Fetch>);
    options.max_retries = Some(0);
    options.stream.hooks = Some(observed.clone() as Arc<dyn StreamHooks>);

    let result = generate_images(model(), images_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    let statuses = observed.statuses.lock().expect("statuses");
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].0, 503);
    assert_eq!(statuses[0].1["retry-after"], "7");
}

#[tokio::test]
async fn rejects_malformed_output_blocks() {
    let script =
        json_script(json!({"output": [{"type": "image", "data": "", "mimeType": "image/png"}]}));

    let result = generate_images(model(), images_context(context_value()), options(&script)).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(result.output.is_empty());
    assert!(
        result
            .error_message
            .expect("message")
            .contains("invalid image block")
    );
}

#[tokio::test]
async fn forwards_input_images_when_supported_and_rejects_them_on_text_only_models() {
    let input_with_image = json!({"input": [
        {"type": "image", "data": "AAAA", "mimeType": "image/png"},
        {"type": "text", "text": "Make it blue"},
    ]});
    let script = json_script(
        json!({"output": [{"type": "image", "data": "BBBB", "mimeType": "image/png"}]}),
    );

    let accepted = generate_images(
        model(),
        images_context(input_with_image.clone()),
        options(&script),
    )
    .await;
    assert_eq!(accepted.stop_reason, OneShotStopReason::Stop);
    assert_eq!(script.requests().len(), 1);

    let text_only = image_model(json!({"id": "nano-banana", "api": "pi-image", "input": ["text"]}));
    let rejected = generate_images(
        text_only,
        images_context(input_with_image),
        options(&script),
    )
    .await;
    assert_eq!(rejected.stop_reason, OneShotStopReason::Error);
    assert!(
        rejected
            .error_message
            .expect("message")
            .contains("does not support image input")
    );
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn reports_aborted_when_the_signal_is_cancelled() {
    let script = json_script(json!({"output": []}));
    let mut options = options(&script);
    let signal = CancellationToken::new();
    signal.cancel();
    options.stream.signal = Some(signal);

    let result = generate_images(model(), images_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Aborted);
    assert!(result.output.is_empty());
}
