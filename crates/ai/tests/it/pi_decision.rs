use std::sync::Arc;

use pixy_ai::{
    api::pi_decision::classify,
    types::{ClassifierModel, OneShotStopReason, StreamHooks},
    utils::http::Fetch,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::support::one_shot::{
    BrokenBody, Observed, classifier_context, classifier_model, classifier_options, json_script,
    status_script,
};

fn model() -> Arc<ClassifierModel> {
    classifier_model(json!({
        "id": "jev-latest", "name": "Jev Latest", "api": "pi-decision", "provider": "radius",
        "baseUrl": "https://radius.example/v1", "input": ["text"],
        "cost": {"input": 0.5, "output": 1.5, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 262144,
    }))
}

fn context_value() -> Value {
    json!({
        "state": {"message": "Looks good, ship it."},
        "questions": {
            "approved": {"type": "bool", "instructions": "Does the user approve?",
                "criteria": {"true": "Approved", "false": "Not approved"}},
            "sentiment": {"type": "choice", "instructions": "What is the sentiment?",
                "criteria": {"positive": "Positive", "negative": "Negative"}},
            "urgency": {"type": "score", "instructions": "How urgent?",
                "criteria": ["low", "medium", "high"]},
        },
    })
}

fn valid_answers() -> Value {
    json!({
        "approved": {"type": "bool", "probability": 0.9},
        "sentiment": {"type": "choice", "choice": "positive",
            "probabilities": {"positive": 0.9, "negative": 0.1}, "confidence": 0.8},
        "urgency": {"type": "score", "score": 1, "confidence": 0.5},
    })
}

fn with_answer(path: &[&str], value: Value) -> Value {
    let mut answers = valid_answers();
    let mut target = &mut answers;
    for key in path {
        target = &mut target[*key];
    }
    *target = value;
    json!({"answers": answers})
}

#[tokio::test]
async fn posts_canonical_context_and_options_and_returns_typed_answers_with_authoritative_cost() {
    let script = json_script(json!({
        "answers": {
            "approved": {"type": "bool", "probability": 0.96},
            "sentiment": {"type": "choice", "choice": "positive",
                "probabilities": {"positive": 0.95, "negative": 0.05}, "confidence": 0.9},
            "urgency": {"type": "score", "score": 0.4, "confidence": 0.8},
        },
        "usage": {"input": 120, "output": 3, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 123,
            "cost": {"input": 0.0001, "output": 0.00001, "cacheRead": 0, "cacheWrite": 0, "total": 0.00011}},
        "responseId": "gen-dec-1",
    }));
    let mut options = classifier_options(Some("radius-key"), script.clone() as Arc<dyn Fetch>);
    options.stream.session_id = Some("sess-1".into());

    let result = classify(model(), classifier_context(context_value()), options).await;

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://radius.example/v1/decision");
    assert_eq!(requests[0].method, "POST");
    let context = context_value();
    assert_eq!(
        requests[0].body,
        json!({
            "model": "jev-latest",
            "context": {"state": context["state"], "questions": context["questions"]},
            "options": {"sessionId": "sess-1"},
        })
    );
    let wire = serde_json::to_value(&result).expect("result");
    assert_eq!(wire["api"], "pi-decision");
    assert_eq!(wire["provider"], "radius");
    assert_eq!(wire["model"], "jev-latest");
    assert_eq!(wire["stopReason"], "stop");
    assert_eq!(wire["responseId"], "gen-dec-1");
    assert_eq!(
        wire["answers"],
        json!({
            "approved": {"type": "bool", "probability": 0.96},
            "sentiment": {"type": "choice", "choice": "positive",
                "probabilities": {"positive": 0.95, "negative": 0.05}, "confidence": 0.9},
            "urgency": {"type": "score", "score": 0.4, "confidence": 0.8},
        })
    );
    assert_eq!(wire["usage"]["input"], 120);
    assert_eq!(wire["usage"]["output"], 3);
    assert_eq!(wire["usage"]["totalTokens"], 123);
    assert_eq!(wire["usage"]["cost"]["total"], 0.00011);
}

#[tokio::test]
async fn returns_an_error_result_when_the_backend_responds_with_an_error_envelope() {
    let script = status_script(
        402,
        json!({"error": {"message": "Insufficient credits", "code": "insufficient_credits"}})
            .to_string(),
        &[("content-type", "application/json")],
    );
    let mut options = classifier_options(Some("radius-key"), script as Arc<dyn Fetch>);
    options.max_retries = Some(0);

    let result = classify(model(), classifier_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(result.answers.is_empty());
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
    let mut options = classifier_options(Some("radius-key"), fetch as Arc<dyn Fetch>);
    options.max_retries = Some(0);
    options.stream.hooks = Some(observed.clone() as Arc<dyn StreamHooks>);

    let result = classify(model(), classifier_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    let statuses = observed.statuses.lock().expect("statuses");
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].0, 503);
    assert_eq!(statuses[0].1["retry-after"], "7");
}

#[tokio::test]
async fn rejects_out_of_range_probabilities_and_unknown_choices() {
    let cases = [
        (
            with_answer(
                &["sentiment"],
                json!({"type": "choice", "choice": "invented",
                    "probabilities": {"positive": 0.9, "negative": 0.1}, "confidence": 0.8}),
            ),
            "unknown choice \"invented\"",
        ),
        (
            with_answer(&["approved", "probability"], json!(1.5)),
            "out-of-range probability",
        ),
        (
            with_answer(
                &["sentiment"],
                json!({"type": "choice", "choice": "toString",
                    "probabilities": {"positive": 0.9, "negative": 0.1}, "confidence": 0.8}),
            ),
            "unknown choice \"toString\"",
        ),
        (
            with_answer(
                &["sentiment", "probabilities"],
                json!({"positive": 0.9, "bogus": 0.1}),
            ),
            "unknown choice \"bogus\"",
        ),
    ];
    for (body, expected) in cases {
        let script = json_script(body);
        let options = classifier_options(Some("radius-key"), script as Arc<dyn Fetch>);
        let result = classify(model(), classifier_context(context_value()), options).await;
        assert_eq!(result.stop_reason, OneShotStopReason::Error, "{expected}");
        let message = result.error_message.expect("message");
        assert!(message.contains(expected), "{message}");
    }
}

#[tokio::test]
async fn forwards_images_when_the_model_supports_image_input_and_rejects_them_on_text_only_models()
{
    let image_model = classifier_model(json!({
        "id": "jev-latest", "api": "pi-decision", "input": ["text", "image"],
    }));
    let images = json!([{"type": "image", "data": "AAAA", "mimeType": "image/png"}]);
    let mut context = context_value();
    context["images"] = images.clone();
    let script = json_script(json!({"answers": valid_answers()}));

    let accepted = classify(
        image_model,
        classifier_context(context.clone()),
        classifier_options(Some("radius-key"), script.clone() as Arc<dyn Fetch>),
    )
    .await;
    assert_eq!(accepted.stop_reason, OneShotStopReason::Stop);
    assert_eq!(script.requests().len(), 1);
    let base = context_value();
    assert_eq!(
        script.requests()[0].body,
        json!({
            "model": "jev-latest",
            "context": {"state": base["state"], "images": images, "questions": base["questions"]},
        })
    );

    let rejected = classify(
        model(),
        classifier_context(context),
        classifier_options(Some("radius-key"), script.clone() as Arc<dyn Fetch>),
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
    let script = json_script(json!({"answers": valid_answers()}));
    let mut options = classifier_options(Some("radius-key"), script as Arc<dyn Fetch>);
    let signal = CancellationToken::new();
    signal.cancel();
    options.stream.signal = Some(signal);

    let result = classify(model(), classifier_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Aborted);
}
