use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use pixy_ai::{
    api::openai_decisions::classify,
    models_generated::provider_catalog,
    types::{ClassifierAnswer, ClassifierModel, OneShotStopReason},
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::{
    provider_support::{Reply, Script},
    support::one_shot::{
        classifier_context, classifier_model, classifier_options, json_script, status_script,
    },
};

fn model() -> Arc<ClassifierModel> {
    classifier_model(json!({
        "id": "gpt-6-luna", "name": "GPT-6 Luna", "api": "openai-decisions", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "input": ["text", "image"],
        "cost": {"input": 0.1, "output": 0, "cacheRead": 0, "cacheWrite": 0,
            "tiers": [{"inputTokensAbove": 272000, "input": 0.2, "output": 0, "cacheRead": 0, "cacheWrite": 0}]},
        "contextWindow": 922000,
    }))
}

fn context_value() -> Value {
    json!({
        "state": {"text": "The deployment succeeded, thank you."},
        "questions": {
            "category": {"type": "choice", "instructions": "Classify the message",
                "criteria": {"success": "Successful", "failure": ""}},
            "satisfaction": {"type": "score", "instructions": "Score satisfaction",
                "criteria": ["low", "neutral", "high"]},
            "approved": {"type": "bool", "instructions": "Does the user approve?",
                "criteria": {"true": "Approval", "false": "No approval"}},
        },
    })
}

fn wire_answers() -> Vec<Value> {
    vec![
        json!({"type": "choice", "name": "category", "choice": "success",
            "probabilities": [{"value": "success", "probability": 0.9}, {"value": "failure", "probability": 0.1}],
            "confidence": 0.8}),
        json!({"type": "score", "name": "satisfaction", "score": 1.8,
            "probabilities": [
                {"value": 0, "label": "low", "probability": 0.05},
                {"value": 1, "label": "neutral", "probability": 0.1},
                {"value": 2, "label": "high", "probability": 0.85},
            ], "confidence": 0.7}),
        json!({"type": "predicate", "name": "approved", "probability": 0.95}),
    ]
}

fn wire_usage() -> Value {
    json!({
        "input_tokens": 164,
        "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
        "output_tokens": 0,
        "output_tokens_details": {"reasoning_tokens": 0},
        "total_tokens": 164,
    })
}

fn image() -> Value {
    json!({"type": "image", "data": "aW1hZ2U=", "mimeType": "image/png"})
}

async fn run(
    model: Arc<ClassifierModel>,
    context: Value,
    script: Arc<Script>,
) -> pixy_ai::types::ClassifierResult {
    classify(
        model,
        classifier_context(context),
        classifier_options(Some("secret"), script as Arc<dyn Fetch>),
    )
    .await
}

#[tokio::test]
async fn maps_questions_to_decisions_types_and_answers_back_by_name() {
    let mut reversed = wire_answers();
    reversed.reverse();
    let script =
        json_script(json!({"model": "gpt-6-luna", "answers": reversed, "usage": wire_usage()}));
    let mut options = classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>);
    options.stream.temperature = Some(1.5);

    let result = classify(model(), classifier_context(context_value()), options).await;

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://api.openai.com/v1/decisions");
    assert_eq!(requests[0].headers["authorization"], "Bearer secret");
    assert_eq!(
        requests[0].body,
        json!({
            "model": "gpt-6-luna",
            "input": json!({"text": "The deployment succeeded, thank you."}).to_string(),
            "questions": [
                {"type": "choice", "name": "category", "instructions": "Classify the message",
                    "choices": [{"value": "success", "description": "Successful"}, {"value": "failure"}]},
                {"type": "score", "name": "satisfaction", "instructions": "Score satisfaction",
                    "levels": [{"label": "low"}, {"label": "neutral"}, {"label": "high"}]},
                {"type": "predicate", "name": "approved",
                    "instructions": "Does the user approve?\n\nTrue means: Approval\nFalse means: No approval"},
            ],
        })
    );
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["category"],
        ClassifierAnswer::Choice {
            choice: "success".into(),
            probabilities: [("success".to_owned(), 0.9), ("failure".to_owned(), 0.1)].into(),
            confidence: 0.8,
        }
    );
    assert_eq!(
        result.answers["satisfaction"],
        ClassifierAnswer::Score {
            score: 1.8,
            confidence: 0.7
        }
    );
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.95 }
    );
    let usage = result.usage.expect("usage");
    assert_eq!(
        (
            usage.input,
            usage.output,
            usage.cache_read,
            usage.total_tokens
        ),
        (164, 0, 0, 164)
    );
    assert!((usage.cost.total - 0.0000164).abs() < 1e-12);
}

#[tokio::test]
async fn prices_long_context_requests_at_the_long_context_input_rate() {
    let script = json_script(json!({
        "answers": wire_answers(), "usage": {"input_tokens": 300000, "output_tokens": 0},
    }));

    let result = run(model(), context_value(), script).await;

    assert!((result.usage.expect("usage").cost.total - 0.06).abs() < 1e-12);
}

#[tokio::test]
async fn reports_cached_and_cache_write_input_tokens_separately_at_the_catalog_price() {
    let luna = provider_catalog("openai")
        .expect("openai catalog")
        .classifier_models
        .iter()
        .find(|model| model.id == "gpt-6-luna")
        .expect("missing OpenAI Decisions model")
        .clone();
    let script = json_script(json!({
        "answers": wire_answers(),
        "usage": {"input_tokens": 2000,
            "input_tokens_details": {"cached_tokens": 1600, "cache_write_tokens": 100},
            "output_tokens": 0, "total_tokens": 2000},
    }));

    let result = run(luna, context_value(), script).await;

    let usage = result.usage.expect("usage");
    assert_eq!(
        (
            usage.input,
            usage.output,
            usage.cache_read,
            usage.cache_write,
            usage.total_tokens
        ),
        (300, 0, 1600, 100, 2000)
    );
    assert!(
        (usage.cost.total - 0.0002).abs() < 1e-12,
        "{}",
        usage.cost.total
    );
}

#[tokio::test]
async fn sends_images_after_the_state_in_one_user_message() {
    let script = json_script(json!({"answers": wire_answers()}));
    let mut context = context_value();
    context["images"] =
        json!([image(), {"type": "image", "data": "aW1hZ2U=", "mimeType": "image/jpeg"}]);

    let result = run(model(), context, script.clone()).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        script.requests()[0].body["input"],
        json!([{"role": "user", "content": [
            {"type": "input_text", "text": json!({"text": "The deployment succeeded, thank you."}).to_string()},
            {"type": "input_image", "image_url": "data:image/png;base64,aW1hZ2U="},
            {"type": "input_image", "image_url": "data:image/jpeg;base64,aW1hZ2U="},
        ]}])
    );
}

#[tokio::test]
async fn rejects_more_than_128_images_before_sending() {
    let script = json_script(json!({"answers": wire_answers()}));
    let mut context = context_value();
    context["images"] = Value::Array(vec![image(); 129]);

    let result = run(model(), context, script.clone()).await;

    assert!(script.requests().is_empty());
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(
        result
            .error_message
            .expect("message")
            .contains("at most 128 images, got 129")
    );
}

#[tokio::test]
async fn fails_the_result_when_a_question_is_refused_and_keeps_the_billed_usage() {
    let answers = vec![
        wire_answers()[0].clone(),
        wire_answers()[1].clone(),
        json!({"type": "refusal", "name": "approved"}),
    ];
    let script = json_script(json!({"answers": answers, "usage": wire_usage()}));

    let result = run(model(), context_value(), script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(result.answers.is_empty());
    assert_eq!(
        result.error_message.as_deref(),
        Some("OpenAI Decisions refused to answer approved")
    );
    assert_eq!(result.usage.expect("usage").input, 164);
}

#[tokio::test]
async fn returns_missing_and_mistyped_answers_as_classifier_errors() {
    let missing = run(
        model(),
        context_value(),
        json_script(json!({"answers": wire_answers()[..2].to_vec()})),
    )
    .await;
    let mistyped = run(
        model(),
        context_value(),
        json_script(json!({"answers": [
            wire_answers()[0].clone(), wire_answers()[1].clone(),
            {"type": "score", "name": "approved"},
        ]})),
    )
    .await;

    assert_eq!(missing.stop_reason, OneShotStopReason::Error);
    assert!(
        missing
            .error_message
            .expect("message")
            .contains("did not return an answer for approved")
    );
    assert_eq!(mistyped.stop_reason, OneShotStopReason::Error);
    assert!(
        mistyped
            .error_message
            .expect("message")
            .contains("did not return a predicate answer for approved")
    );
}

#[tokio::test]
async fn preserves_prototype_sensitive_question_ids_in_answers() {
    let context = json!({
        "state": {},
        "questions": serde_json::from_str::<Value>(
            r#"{"__proto__":{"type":"bool","instructions":"Is this true?","criteria":{"true":"Yes","false":"No"}}}"#,
        ).expect("questions"),
    });
    let script = json_script(
        json!({"answers": [{"type": "predicate", "name": "__proto__", "probability": 0.75}]}),
    );

    let result = run(model(), context, script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["__proto__"],
        ClassifierAnswer::Bool { probability: 0.75 }
    );
}

#[tokio::test]
async fn does_not_retry_gateway_timeouts_and_explains_them_instead_of_returning_the_html_page() {
    let script = status_script(
        504,
        "<!DOCTYPE html><html>Gateway time-out</html>",
        &[("retry-after-ms", "0")],
    );

    let result = run(model(), context_value(), script.clone()).await;

    assert_eq!(script.requests().len(), 1);
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    let message = result.error_message.expect("message");
    assert!(
        message.contains("OpenAI Decisions error (504): the request timed out at the gateway"),
        "{message}"
    );
    assert!(!message.contains("<html>"));
}

#[tokio::test]
async fn still_retries_other_server_errors() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = attempts.clone();
    let body = json!({"answers": wire_answers()}).to_string();
    let script = Script::new(move |_, _| {
        if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            Reply::with_status(503, "busy").header("retry-after-ms", "0")
        } else {
            Reply::with_status(200, body.clone())
        }
    });

    let result = run(model(), context_value(), script).await;

    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
}

#[tokio::test]
async fn includes_the_api_error_body_for_other_http_failures() {
    let script = status_script(
        400,
        json!({"error": {"message": "Decision input exceeds the token limit.", "type": "invalid_request_error"}})
            .to_string(),
        &[],
    );
    let mut options = classifier_options(Some("secret"), script as Arc<dyn Fetch>);
    options.max_retries = Some(0);

    let result = classify(model(), classifier_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    let message = result.error_message.expect("message");
    assert!(
        message.contains("OpenAI Decisions error (400)"),
        "{message}"
    );
    assert!(
        message.contains("Decision input exceeds the token limit."),
        "{message}"
    );
}

#[tokio::test]
async fn rejects_models_for_other_classifier_apis_and_missing_api_keys() {
    let script = json_script(json!({"answers": wire_answers()}));
    let other = classifier_model(json!({
        "id": "gpt-6-luna", "api": "typesafe-system-one", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1",
    }));
    let other_api = run(other, context_value(), script.clone()).await;
    let no_key = classify(
        model(),
        classifier_context(context_value()),
        classifier_options(None, script.clone() as Arc<dyn Fetch>),
    )
    .await;

    assert!(script.requests().is_empty());
    assert!(
        other_api
            .error_message
            .expect("message")
            .contains("Unsupported classifier API: typesafe-system-one")
    );
    assert!(
        no_key
            .error_message
            .expect("message")
            .contains("No API key for provider: openai")
    );
}
