use std::sync::Arc;

use pixy_ai::{
    images::generate_images, images_api_registry::ImagesApiRegistry, types::OneShotStopReason,
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::{
    completions_support::{completions_model, run_responses, run_stream},
    provider_support::{Reply, Script, context, message, model},
    support::one_shot::{image_model, images_context, images_options, status_script},
};

fn hello() -> pixy_ai::types::TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": 0}),
        )],
        vec![],
    )
}

fn forbidden(body: Value) -> Arc<Script> {
    let text = body.to_string();
    Script::constant(move || {
        Reply::with_status(403, text.clone()).header("content-type", "application/json")
    })
}

fn open_router_model() -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "test-model",
        "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1",
        "contextWindow": 1000,
        "maxTokens": 100,
    }))
}

#[tokio::test]
async fn surfaces_the_http_body_reason_instead_of_an_opaque_status_message_openrouter_chat_images()
{
    let model = image_model(json!({
        "id": "google/gemini-2.5-flash-image", "name": "Gemini 2.5 Flash Image",
        "api": "openrouter-chat-images", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "input": ["text", "image"],
        "output": ["image", "text"],
        "cost": {"input": 0.3, "output": 2.5, "cacheRead": 0.03, "cacheWrite": 0.083333},
    }));
    let script = status_script(
        403,
        json!({"error": "blocked by gateway WAF"}).to_string(),
        &[("content-type", "application/json")],
    );
    let mut options = images_options(Some("test"), script as Arc<dyn Fetch>);
    options.stream.max_retries = 0;
    let output = generate_images(
        &ImagesApiRegistry::with_builtins(),
        model,
        images_context(json!({"input": [{"type": "text", "text": "Generate a dog"}]})),
        options,
    )
    .await
    .expect("registered api");
    assert_eq!(output.stop_reason, OneShotStopReason::Error);
    let text = output.error_message.expect("error message");
    assert!(text.contains("403"), "{text}");
    assert!(text.contains("blocked by gateway WAF"), "{text}");
    assert_ne!(text, "403 status code (no body)");
}

#[tokio::test]
async fn openai_completions_surfaces_status_and_body() {
    let outcome = run_stream(
        &open_router_model(),
        hello(),
        json!({"maxRetries": 0}),
        forbidden(json!({"error": "blocked by gateway WAF"})),
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "error");
    let text = outcome.message["errorMessage"]
        .as_str()
        .expect("error message");
    assert!(text.contains("403"), "{text}");
    assert!(text.contains("blocked by gateway WAF"), "{text}");
    assert_ne!(text, "403 status code (no body)");
}

#[tokio::test]
async fn openai_completions_does_not_double_print_the_open_router_metadata_raw_extra() {
    let outcome = run_stream(
        &open_router_model(),
        hello(),
        json!({"maxRetries": 0}),
        forbidden(json!({
            "message": "Provider returned error",
            "code": 403,
            "metadata": {"raw": "upstream WAF blocked policy XYZ"},
        })),
    )
    .await;
    let text = outcome.message["errorMessage"]
        .as_str()
        .expect("error message");
    assert_eq!(
        text.matches("upstream WAF blocked policy XYZ").count(),
        1,
        "{text}"
    );
}

#[tokio::test]
async fn openai_responses_keeps_the_prefix_and_surfaces_the_body() {
    let model = model(json!({
        "id": "gpt-test", "name": "GPT Test", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "contextWindow": 1000, "maxTokens": 100,
    }));
    let outcome = run_responses(
        &model,
        hello(),
        json!({"maxRetries": 0}),
        forbidden(json!({"error": "blocked by gateway WAF"})),
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "error");
    let text = outcome.message["errorMessage"]
        .as_str()
        .expect("error message");
    assert!(text.contains("OpenAI API error (403)"), "{text}");
    assert!(text.contains("blocked by gateway WAF"), "{text}");
}
