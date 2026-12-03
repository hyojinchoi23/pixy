use std::sync::Arc;

use pixy_ai::{
    api::system_one_shared::{
        ResolvedSystemOneCompat, SystemOneImageInput, SystemOneTransport, SystemOneWireRequest,
        classify_system_one,
    },
    types::{ClassifierAnswer, ClassifierModel, OneShotStopReason},
    utils::{ProviderFailure, http::Fetch},
};
use serde_json::{Map, Value, json};

use crate::{
    provider_support::Script,
    support::one_shot::{classifier_context, classifier_model, classifier_options, json_script},
};

struct Transport(SystemOneImageInput, bool);

impl SystemOneTransport for Transport {
    fn api(&self) -> &str {
        "typesafe-system-one"
    }

    fn label(&self) -> &str {
        "Test System One"
    }

    fn detect_compat(&self, _model: &ClassifierModel) -> ResolvedSystemOneCompat {
        ResolvedSystemOneCompat {
            image_input: self.0,
            send_image_opt_in_header: self.1,
        }
    }

    fn url(&self, model: &ClassifierModel) -> Result<String, ProviderFailure> {
        Ok(format!(
            "{}/system-one",
            model.base_url.trim_end_matches('/')
        ))
    }

    fn payload(&self, model: &ClassifierModel, request: SystemOneWireRequest) -> Value {
        let mut payload = Map::new();
        payload.insert("model".into(), json!(model.id));
        payload.insert("state".into(), request.state);
        payload.insert("questions".into(), Value::Object(request.questions));
        if let Some(assets) = request.assets {
            payload.insert("assets".into(), Value::Object(assets));
        }
        if let Some(images) = request.images {
            payload.insert("images".into(), json!(images));
        }
        Value::Object(payload)
    }

    fn output(&self, body: &Value) -> Result<Map<String, Value>, ProviderFailure> {
        body.as_object().cloned().ok_or_else(|| {
            ProviderFailure::plain("Test System One returned an unexpected response")
        })
    }
}

fn model(props: Value) -> Arc<ClassifierModel> {
    let mut base = json!({
        "id": "jev", "api": "typesafe-system-one", "provider": "typesafe",
        "baseUrl": "https://api.typesafe.test", "input": ["text", "image"],
        "cost": {"input": 1, "output": 0, "cacheRead": 0, "cacheWrite": 0},
    });
    for (key, value) in props.as_object().expect("props") {
        base[key] = value.clone();
    }
    classifier_model(base)
}

fn context_value() -> Value {
    json!({
        "state": {"text": "ok"},
        "questions": {
            "approved": {"type": "bool", "instructions": "Approved?", "criteria": {"true": "yes", "false": "no"}},
            "kind": {"type": "choice", "instructions": "Kind?", "criteria": {"a": "A", "b": "B"}},
        },
    })
}

fn answers() -> Value {
    json!({
        "approved": {"type": "noul", "noul": 0.8},
        "kind": {"type": "choice", "choice": "a", "probabilities": {"a": 0.7, "b": 0.3}, "confidence": 0.4},
    })
}

fn image(mime: &str) -> Value {
    json!({"type": "image", "data": "aW1n", "mimeType": mime})
}

async fn run(
    transport: &Transport,
    model: Arc<ClassifierModel>,
    context: Value,
    script: &Arc<Script>,
) -> pixy_ai::types::ClassifierResult {
    classify_system_one(
        transport,
        model,
        classifier_context(context),
        classifier_options(Some("key"), script.clone() as Arc<dyn Fetch>),
    )
    .await
}

#[tokio::test]
async fn maps_public_bool_questions_and_answers_to_noul_values() {
    let script = json_script(json!({"id": "gen-1", "answers": answers()}));
    let transport = Transport(SystemOneImageInput::Assets, true);

    let result = run(&transport, model(json!({})), context_value(), &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(result.response_id.as_deref(), Some("gen-1"));
    assert_eq!(
        script.requests()[0].body["questions"]["approved"]["type"],
        "noul"
    );
    assert_eq!(
        script.requests()[0].body["questions"]["kind"]["type"],
        "choice"
    );
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.8 }
    );
}

#[tokio::test]
async fn sends_images_as_assets_with_the_opt_in_header_and_rejects_unsupported_formats() {
    let script = json_script(json!({"answers": answers()}));
    let transport = Transport(SystemOneImageInput::Assets, true);
    let mut context = context_value();
    context["images"] = json!([image("image/png"), image("image/jpeg")]);

    let result = run(&transport, model(json!({})), context.clone(), &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    let request = &script.requests()[0];
    assert_eq!(request.headers["typesafe-danger-zone-images"], "true");
    assert_eq!(
        request.body["assets"],
        json!({
            "<image-1>": {"type": "image", "format": "png", "data_base64": "aW1n"},
            "<image-2>": {"type": "image", "format": "jpeg", "data_base64": "aW1n"},
        })
    );
    assert_eq!(
        request.body["state"],
        json!(["<image-1>", "<image-2>", {"text": "ok"}])
    );

    context["images"] = json!([image("image/webp")]);
    let rejected = run(&transport, model(json!({})), context, &script).await;
    assert_eq!(rejected.stop_reason, OneShotStopReason::Error);
    assert!(
        rejected
            .error_message
            .expect("message")
            .contains("accepts PNG and JPEG images for jev, got image/webp")
    );
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn sends_images_as_data_urls_and_limits_them_to_four() {
    let script = json_script(json!({"answers": answers()}));
    let transport = Transport(SystemOneImageInput::Images, false);
    let mut context = context_value();
    context["images"] = json!([image("image/webp")]);

    let result = run(&transport, model(json!({})), context.clone(), &script).await;
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        script.requests()[0].body["images"],
        json!(["data:image/webp;base64,aW1n"])
    );
    assert!(
        !script.requests()[0]
            .headers
            .contains_key("typesafe-danger-zone-images")
    );

    context["images"] = Value::Array(vec![image("image/png"); 5]);
    let rejected = run(&transport, model(json!({})), context, &script).await;
    assert!(
        rejected
            .error_message
            .expect("message")
            .contains("accepts at most 4 images for jev, got 5")
    );
}

#[tokio::test]
async fn places_image_url_parts_before_the_state_and_lets_compat_override_the_detected_form() {
    let script = json_script(json!({"answers": answers()}));
    let transport = Transport(SystemOneImageInput::Assets, true);
    let mut context = context_value();
    context["images"] = json!([image("image/png")]);
    let overridden =
        model(json!({"compat": {"imageInput": "state-image-urls", "sendImageOptInHeader": false}}));

    let result = run(&transport, overridden, context, &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    let request = &script.requests()[0];
    assert_eq!(
        request.body["state"],
        json!([{"type": "image_url", "image_url": {"url": "data:image/png;base64,aW1n"}}, {"text": "ok"}])
    );
    assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
}

#[tokio::test]
async fn rejects_image_input_for_text_only_models_and_other_apis_before_sending() {
    let script = json_script(json!({"answers": answers()}));
    let transport = Transport(SystemOneImageInput::Assets, true);
    let mut context = context_value();
    context["images"] = json!([image("image/png")]);

    let text_only = run(
        &transport,
        model(json!({"input": ["text"]})),
        context,
        &script,
    )
    .await;
    let other_api = run(
        &transport,
        model(json!({"api": "pi-decision"})),
        context_value(),
        &script,
    )
    .await;

    assert!(
        text_only
            .error_message
            .expect("message")
            .contains("Test System One does not support image input for jev")
    );
    assert!(
        other_api
            .error_message
            .expect("message")
            .contains("Unsupported classifier API: pi-decision")
    );
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn trusts_the_open_router_reported_cost_only_with_its_byok_accounting() {
    let usage = |extra: Value| {
        let mut usage = json!({"input_tokens": 1000, "output_tokens": 0});
        for (key, value) in extra.as_object().expect("extra") {
            usage[key] = value.clone();
        }
        usage
    };
    let transport = Transport(SystemOneImageInput::StateImageUrls, false);
    let open_router =
        model(json!({"provider": "openrouter", "baseUrl": "https://openrouter.ai/api/v1"}));

    let billed = run(
        &transport,
        open_router.clone(),
        context_value(),
        &json_script(
            json!({"answers": answers(), "usage": usage(json!({"cost": 0.5, "is_byok": false}))}),
        ),
    )
    .await;
    let unreported = run(
        &transport,
        open_router,
        context_value(),
        &json_script(json!({"answers": answers(), "usage": usage(json!({"cost": 0.5}))})),
    )
    .await;
    let other_provider = run(
        &transport,
        model(json!({})),
        context_value(),
        &json_script(
            json!({"answers": answers(), "usage": usage(json!({"cost": 0.5, "is_byok": false}))}),
        ),
    )
    .await;

    let billed = billed.usage.expect("usage").cost;
    assert_eq!(
        (billed.total, billed.total_from_provider),
        (0.5, Some(true))
    );
    let unreported = unreported.usage.expect("usage").cost;
    assert_eq!(unreported.total_from_provider, Some(false));
    assert!((unreported.total - 0.001).abs() < 1e-12);
    assert_eq!(
        other_provider
            .usage
            .expect("usage")
            .cost
            .total_from_provider,
        Some(false)
    );
}

#[tokio::test]
async fn merges_request_headers_case_insensitively_and_lets_null_suppress_a_default() {
    let script = json_script(json!({"answers": answers()}));
    let transport = Transport(SystemOneImageInput::Assets, true);
    let mut context = context_value();
    context["images"] = json!([image("image/png")]);
    let mut options = classifier_options(Some("key"), script.clone() as Arc<dyn Fetch>);
    options
        .stream
        .headers
        .insert("TYPESAFE-DANGER-ZONE-IMAGES".into(), Some("false".into()));
    options.stream.headers.insert("user-agent".into(), None);

    let result = classify_system_one(
        &transport,
        model(json!({})),
        classifier_context(context),
        options,
    )
    .await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    let request = &script.requests()[0];
    assert_eq!(request.headers["typesafe-danger-zone-images"], "false");
    assert!(!request.headers.contains_key("user-agent"));
}

#[tokio::test]
async fn returns_malformed_answers_as_classifier_errors() {
    let transport = Transport(SystemOneImageInput::Assets, true);
    let script = json_script(json!({"answers": {"approved": {"type": "noul", "noul": 0.8}}}));

    let result = run(&transport, model(json!({})), context_value(), &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(result.answers.is_empty());
    assert_eq!(
        result.error_message.as_deref(),
        Some("Test System One did not return an answer for kind")
    );
}
