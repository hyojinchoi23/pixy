use std::sync::Arc;

use pixy_ai::{
    models::{CreateModelsOptions, Models, create_models},
    providers::{
        all::get_builtin_classifier_model, cloudflare_workers_ai::cloudflare_workers_ai_provider,
    },
    types::{
        AnyModel, ClassifierAnswer, ClassifierModel, ClassifierOptions, ClassifierResult,
        ModelType, OneShotStopReason,
    },
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::{
    provider_support::Script,
    support::one_shot::{classifier_context, json_script},
};

fn context_value() -> Value {
    json!({
        "state": {"message": "Help! My payouts have been failing for 3 days."},
        "questions": {
            "is_urgent": {
                "type": "bool", "instructions": "Does this convey urgency?",
                "criteria": {"true": "Explicitly time-sensitive", "false": "No urgency expressed"},
            },
            "department": {
                "type": "choice", "instructions": "Which team should handle this?",
                "criteria": {"billing": "Payments", "technical": "Bugs"},
            },
        },
    })
}

fn jev_output() -> Value {
    json!({
        "model": "jev-1.13.0",
        "answers": {
            "is_urgent": {"type": "noul", "noul": 0.95},
            "department": {
                "type": "choice", "choice": "billing", "confidence": 0.8,
                "probabilities": {"billing": 0.87, "technical": 0.13},
            },
        },
        "usage": {"input_tokens": 426, "output_tokens": 73},
    })
}

fn rest_response(state: &str, result: Value) -> Value {
    json!({
        "result": {"state": state, "result": result, "gatewayMetadata": {"keySource": "Unified"}},
        "success": true, "errors": [], "messages": [],
    })
}

fn clef_output() -> Value {
    json!({
        "model": "clef",
        "answers": {
            "is_urgent": {"type": "noul", "noul": 0.9912},
            "department": {
                "type": "choice", "choice": "technical", "confidence": 0.4538,
                "probabilities": {"billing": 0.1632, "technical": 0.8368},
            },
        },
        "usage": {"input_tokens": 222, "output_tokens": 0},
    })
}

fn clef_response() -> Value {
    json!({"result": clef_output(), "success": true, "errors": [], "messages": []})
}

fn setup() -> Models {
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(cloudflare_workers_ai_provider());
    models
}

fn classifier(models: &Models, id: &str) -> Arc<ClassifierModel> {
    let Some(AnyModel::Classifier(model)) =
        models.get_model_of_type(ModelType::Classifier, "cloudflare-workers-ai", id)
    else {
        panic!("missing Cloudflare {id} model");
    };
    model
}

fn options(script: &Arc<Script>) -> ClassifierOptions {
    let mut options = ClassifierOptions::default();
    options.stream.api_key = Some("cf-key".into());
    options
        .stream
        .env
        .insert("CLOUDFLARE_ACCOUNT_ID".into(), "account-id".into());
    options.stream.fetch = Some(script.clone() as Arc<dyn Fetch>);
    options
}

async fn classify(
    models: &Models,
    model: Arc<ClassifierModel>,
    context: Value,
    script: &Arc<Script>,
) -> ClassifierResult {
    models
        .classify(model, classifier_context(context), options(script))
        .await
}

fn with_images(images: Vec<Value>) -> Value {
    let mut context = context_value();
    context["images"] = Value::Array(images);
    context
}

fn png() -> Value {
    json!({"type": "image", "data": "cG5n", "mimeType": "image/png"})
}

const RUN_URL: &str = "https://api.cloudflare.com/client/v4/accounts/account-id/ai/run";

#[test]
fn exposes_jev_only_through_classifier_catalog_accessors() {
    let models = setup();
    let jev = classifier(&models, "typesafe/jev");

    let builtin =
        get_builtin_classifier_model("cloudflare-workers-ai", "typesafe/jev").expect("builtin jev");
    assert_eq!(
        serde_json::to_value(&*jev).expect("jev"),
        serde_json::to_value(&*builtin).expect("builtin")
    );
    assert_eq!(jev.api, "cloudflare-workers-ai-system-one");
    assert!(
        models
            .get_model("cloudflare-workers-ai", "typesafe/jev")
            .is_none()
    );
}

#[tokio::test]
async fn runs_jev_through_the_account_scoped_ai_run_endpoint() {
    let models = setup();
    let jev = classifier(&models, "typesafe/jev");
    let script = json_script(rest_response("Completed", jev_output()));

    let result = classify(&models, jev, context_value(), &script).await;

    let request = &script.requests()[0];
    assert_eq!(request.url, RUN_URL);
    assert_eq!(request.body["model"], "typesafe/jev");
    assert_eq!(request.body["input"]["state"], context_value()["state"]);
    assert_eq!(
        request.body["input"]["questions"]["is_urgent"]["type"],
        "noul"
    );
    assert_eq!(
        request.body["input"]["questions"]["department"]["type"],
        "choice"
    );
    assert_eq!(request.headers["authorization"], "Bearer cf-key");
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["is_urgent"],
        ClassifierAnswer::Bool { probability: 0.95 }
    );
    assert!(matches!(
        &result.answers["department"],
        ClassifierAnswer::Choice { choice, confidence, .. } if choice == "billing" && *confidence == 0.8
    ));
    let usage = result.usage.expect("usage");
    assert_eq!(
        (usage.input, usage.output, usage.total_tokens),
        (426, 73, 499)
    );
}

#[tokio::test]
async fn runs_clef_models_through_ai_run_and_parses_their_direct_output() {
    for (id, input_price) in [
        ("@cf/cloudflare/clef", 0.24),
        ("@cf/cloudflare/clef-flash", 0.038),
        ("@cf/cloudflare/clef-omni", 0.15),
    ] {
        let models = setup();
        let clef = classifier(&models, id);
        let script = json_script(clef_response());

        let result = classify(&models, clef, context_value(), &script).await;

        let request = &script.requests()[0];
        assert_eq!(request.url, RUN_URL);
        assert_eq!(request.body["model"], id);
        assert_eq!(request.body["input"]["state"], context_value()["state"]);
        assert_eq!(
            request.body["input"]["questions"]["is_urgent"]["type"],
            "noul"
        );
        assert_eq!(result.stop_reason, OneShotStopReason::Stop, "{id}");
        assert_eq!(
            result.answers["is_urgent"],
            ClassifierAnswer::Bool {
                probability: 0.9912
            }
        );
        assert!(matches!(
            &result.answers["department"],
            ClassifierAnswer::Choice { choice, confidence, .. } if choice == "technical" && *confidence == 0.4538
        ));
        let usage = result.usage.expect("usage");
        assert_eq!(
            (usage.input, usage.output, usage.total_tokens),
            (222, 0, 222)
        );
        assert!((usage.cost.input - (222.0 * input_price) / 1_000_000.0).abs() < 1e-9);
    }
}

#[tokio::test]
async fn sends_images_to_clef_as_data_urls() {
    let models = setup();
    let clef = classifier(&models, "@cf/cloudflare/clef");
    let script = json_script(clef_response());

    let result = classify(
        &models,
        clef,
        with_images(vec![
            png(),
            json!({"type": "image", "data": "d2VicA==", "mimeType": "image/webp"}),
        ]),
        &script,
    )
    .await;

    let request = &script.requests()[0];
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        request.body["input"],
        json!({
            "state": context_value()["state"],
            "questions": request.body["input"]["questions"],
            "images": ["data:image/png;base64,cG5n", "data:image/webp;base64,d2VicA=="],
        })
    );
    assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
}

#[tokio::test]
async fn reads_the_image_form_from_compat_before_the_model_id() {
    let models = setup();
    let clef = classifier(&models, "@cf/cloudflare/clef");
    let jev = classifier(&models, "typesafe/jev");
    assert_eq!(
        clef.compat,
        json!({"imageInput": "images"}).as_object().cloned()
    );
    assert_eq!(
        jev.compat,
        json!({"imageInput": "assets"}).as_object().cloned()
    );
    let script = json_script(clef_response());
    let mut finetune = (*jev).clone();
    finetune.id = "@cf/acme/clef-finetune".into();
    finetune.input = serde_json::from_value(json!(["text", "image"])).expect("input");
    finetune.compat = json!({"imageInput": "images"}).as_object().cloned();

    classify(
        &models,
        Arc::new(finetune),
        with_images(vec![png()]),
        &script,
    )
    .await;

    let input = &script.requests()[0].body["input"];
    assert_eq!(input["images"], json!(["data:image/png;base64,cG5n"]));
    assert!(input.get("assets").is_none());
}

#[tokio::test]
async fn rejects_more_than_four_images_for_clef_before_sending() {
    let models = setup();
    let clef = classifier(&models, "@cf/cloudflare/clef-flash");
    let script = json_script(json!({"result": clef_output(), "success": true}));

    let result = classify(&models, clef, with_images(vec![png(); 5]), &script).await;

    assert!(script.requests().is_empty());
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        result.error_message.as_deref(),
        Some("Cloudflare Workers AI accepts at most 4 images for @cf/cloudflare/clef-flash, got 5")
    );
}

#[tokio::test]
async fn sends_images_to_jev_as_system_one_assets() {
    for id in ["typesafe/jev", "typesafe/jev-1.14.0"] {
        let models = setup();
        let jev = classifier(&models, id);
        let script = json_script(rest_response("Completed", jev_output()));

        let result = classify(&models, jev, with_images(vec![png()]), &script).await;

        let request = &script.requests()[0];
        assert_eq!(result.stop_reason, OneShotStopReason::Stop, "{id}");
        assert_eq!(request.body["model"], id);
        assert_eq!(
            request.body["input"]["state"],
            json!(["<image-1>", context_value()["state"]])
        );
        assert_eq!(
            request.body["input"]["assets"],
            json!({"<image-1>": {"type": "image", "format": "png", "data_base64": "cG5n"}})
        );
        assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
    }
}

#[tokio::test]
async fn reports_runs_that_did_not_complete() {
    let models = setup();
    let jev = classifier(&models, "typesafe/jev");
    let script = json_script(rest_response("Queued", Value::Null));

    let result = classify(&models, jev, context_value(), &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(
        result
            .error_message
            .expect("message")
            .contains("run did not complete (state: Queued)")
    );
}

#[tokio::test]
async fn reports_cloudflare_envelope_errors() {
    let models = setup();
    let jev = classifier(&models, "typesafe/jev");
    let script = json_script(
        json!({"success": false, "errors": [{"code": 5007, "message": "No such model"}], "result": null}),
    );

    let result = classify(&models, jev, context_value(), &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(
        result
            .error_message
            .expect("message")
            .contains("Cloudflare Workers AI error: No such model")
    );
}
