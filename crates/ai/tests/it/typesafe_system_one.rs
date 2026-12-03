use std::sync::Arc;

use pixy_ai::{
    api::typesafe_system_one::classify,
    models::{CreateModelsOptions, Models, Provider, create_models},
    providers::{
        github_copilot::github_copilot_provider, opencode::opencode_provider,
        openrouter::openrouter_provider, typesafe::typesafe_provider,
        vercel_ai_gateway::vercel_ai_gateway_provider,
    },
    types::{AnyModel, ClassifierAnswer, ClassifierModel, ClassifierResult, OneShotStopReason},
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::{
    provider_support::{Reply, Script},
    support::one_shot::{classifier_context, classifier_model, classifier_options, json_script},
};

fn model(props: Value) -> Arc<ClassifierModel> {
    let mut base = json!({
        "id": "jev-latest", "name": "Jev", "api": "typesafe-system-one", "provider": "typesafe",
        "baseUrl": "https://api.typesafe.ai/v1/", "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 64000,
    });
    for (key, value) in props.as_object().expect("props") {
        base[key] = value.clone();
    }
    classifier_model(base)
}

fn open_router_model(cost_input: f64) -> Arc<ClassifierModel> {
    model(json!({
        "id": "typesafe/jev-1.13", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1",
        "cost": {"input": cost_input, "output": 0, "cacheRead": 0, "cacheWrite": 0},
    }))
}

fn context_value() -> Value {
    json!({
        "state": {"text": "The deployment succeeded, thank you."},
        "questions": {
            "category": {
                "type": "choice", "instructions": "Classify the message",
                "criteria": {"success": "Successful", "failure": "Failed"},
            },
            "satisfaction": {
                "type": "score", "instructions": "Score satisfaction",
                "criteria": ["low", "neutral", "high"],
            },
            "approved": {
                "type": "bool", "instructions": "Does the user approve?",
                "criteria": {"true": "Approval", "false": "No approval"},
            },
        },
    })
}

fn wire_answers() -> Value {
    json!({
        "category": {
            "type": "choice", "choice": "success",
            "probabilities": {"success": 0.9, "failure": 0.1}, "confidence": 0.8,
        },
        "satisfaction": {"type": "score", "score": 2, "confidence": 0.7},
        "approved": {"type": "noul", "noul": 0.95},
    })
}

fn image(data: &str, mime: &str) -> Value {
    json!({"type": "image", "data": data, "mimeType": mime})
}

async fn run(
    model: Arc<ClassifierModel>,
    context: Value,
    script: &Arc<Script>,
) -> ClassifierResult {
    classify(
        model,
        classifier_context(context),
        classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>),
    )
    .await
}

fn with_images(images: Vec<Value>) -> Value {
    let mut context = context_value();
    context["images"] = Value::Array(images);
    context
}

#[tokio::test]
async fn maps_public_bool_questions_and_answers_to_type_safe_noul_values() {
    let script = json_script(json!({"answers": wire_answers()}));
    let mut options = classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>);
    options.stream.temperature = Some(1.5);
    let result = classify(
        model(json!({})),
        classifier_context(context_value()),
        options,
    )
    .await;
    let priced_script = json_script(
        json!({"answers": wire_answers(), "usage": {"input_tokens": 308, "output_tokens": 23}}),
    );
    let priced = run(
        model(json!({"cost": {"input": 0.042, "output": 0, "cacheRead": 0, "cacheWrite": 0}})),
        context_value(),
        &priced_script,
    )
    .await;

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://api.typesafe.ai/v1/systemone");
    assert_eq!(requests[0].body["model"], "jev-latest");
    assert_eq!(requests[0].body["questions"]["category"]["type"], "choice");
    assert_eq!(
        requests[0].body["questions"]["satisfaction"]["type"],
        "score"
    );
    assert_eq!(requests[0].body["questions"]["approved"]["type"], "noul");
    assert!(requests[0].body.get("temperature").is_none());
    assert_eq!(requests[0].headers["authorization"], "Bearer secret");
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.95 }
    );
    assert!(matches!(
        &result.answers["category"],
        ClassifierAnswer::Choice { choice, .. } if choice == "success"
    ));
    assert_eq!(
        result.answers["satisfaction"],
        ClassifierAnswer::Score {
            score: 2.0,
            confidence: 0.7
        }
    );
    assert!(result.usage.is_none());
    let usage = priced.usage.expect("usage");
    assert_eq!(
        (usage.input, usage.output, usage.total_tokens),
        (308, 23, 331)
    );
    assert!((usage.cost.total - 0.000012936).abs() < 1e-12);
}

#[tokio::test]
async fn posts_open_router_system_one_requests_to_its_type_safe_compatible_endpoint() {
    let script = json_script(json!({
        "model": "typesafe/jev-1.14-20261014",
        "answers": wire_answers(),
        "usage": {
            "input_tokens": 304, "output_tokens": 20, "cost": 0.000012768, "is_byok": false,
            "cost_details": {
                "upstream_inference_cost": 0.000012768,
                "upstream_inference_prompt_cost": 0.000012768,
                "upstream_inference_completions_cost": 0,
            },
        },
        "id": "gen-dec-1795523851-QIfD0w71U1hnQQndirYC",
        "provider": "TypeSafe",
    }));

    let result = run(open_router_model(0.042), context_value(), &script).await;

    let request = &script.requests()[0];
    assert_eq!(request.url, "https://openrouter.ai/api/v1/systemone");
    assert_eq!(request.body["model"], "typesafe/jev-1.13");
    assert_eq!(request.body["state"], context_value()["state"]);
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        result.answers["approved"],
        ClassifierAnswer::Bool { probability: 0.95 }
    );
    assert_eq!(
        result.response_id.as_deref(),
        Some("gen-dec-1795523851-QIfD0w71U1hnQQndirYC")
    );
    let usage = result.usage.expect("usage");
    assert_eq!(
        (usage.input, usage.output, usage.total_tokens),
        (304, 20, 324)
    );
    assert_eq!(usage.cost.total, 0.000012768);
    assert_eq!(usage.cost.total_from_provider, Some(true));
}

#[tokio::test]
async fn trusts_open_router_system_one_cost_only_with_its_byok_accounting_like_chat_usage() {
    let respond = |usage: Value| {
        json_script(
            json!({"id": "gen-dec-2", "provider": "TypeSafe", "answers": wire_answers(), "usage": usage}),
        )
    };

    let billed = run(
        open_router_model(0.042),
        context_value(),
        &respond(
            json!({"input_tokens": 308, "output_tokens": 23, "cost": 0.00002, "is_byok": false}),
        ),
    )
    .await;
    let bare_cost = run(
        open_router_model(0.042),
        context_value(),
        &respond(json!({"input_tokens": 308, "output_tokens": 23, "cost": 0.00002})),
    )
    .await;
    let byok = run(
        open_router_model(0.042),
        context_value(),
        &respond(json!({
            "input_tokens": 308, "output_tokens": 23, "cost": 0.000001, "is_byok": true,
            "cost_details": {
                "upstream_inference_cost": 0.00002,
                "upstream_inference_prompt_cost": 0.00002,
                "upstream_inference_completions_cost": 0,
            },
        })),
    )
    .await;
    let native = run(
        model(json!({})),
        context_value(),
        &respond(
            json!({"input_tokens": 308, "output_tokens": 23, "cost": 0.00002, "is_byok": false}),
        ),
    )
    .await;

    let billed_cost = billed.usage.expect("usage").cost;
    assert_eq!(
        (billed_cost.total, billed_cost.total_from_provider),
        (0.00002, Some(true))
    );
    assert!((billed_cost.input - 0.000012936).abs() < 1e-12);
    let bare = bare_cost.usage.expect("usage").cost;
    assert!((bare.total - 0.000012936).abs() < 1e-12);
    assert_eq!(bare.total_from_provider, Some(false));
    let byok_cost = byok.usage.expect("usage").cost;
    assert!((byok_cost.total - 0.000021).abs() < 1e-12);
    assert_eq!(byok_cost.total_from_provider, Some(true));
    assert_eq!(
        native.usage.expect("usage").cost.total_from_provider,
        Some(false)
    );
    assert_eq!(native.response_id.as_deref(), Some("gen-dec-2"));
}

#[tokio::test]
async fn rejects_models_for_other_classifier_apis() {
    let script = json_script(json!({"answers": wire_answers()}));

    let result = run(
        model(json!({"api": "cloudflare-workers-ai-system-one"})),
        context_value(),
        &script,
    )
    .await;

    assert!(script.requests().is_empty());
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(
        result
            .error_message
            .expect("message")
            .contains("Unsupported classifier API: cloudflare-workers-ai-system-one")
    );
}

#[tokio::test]
async fn rejects_image_input_for_text_only_models_before_sending() {
    let script = json_script(json!({"answers": wire_answers()}));

    let result = run(
        model(json!({})),
        with_images(vec![image("aW1hZ2U=", "image/png")]),
        &script,
    )
    .await;

    assert!(script.requests().is_empty());
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        result.error_message.as_deref(),
        Some("System One API does not support image input for jev-latest")
    );
}

#[tokio::test]
async fn sends_images_to_type_safe_as_assets_with_the_opt_in_header() {
    let script = json_script(json!({"answers": wire_answers()}));
    let image_model = model(json!({"input": ["text", "image"]}));

    let result = run(
        image_model.clone(),
        with_images(vec![
            image("cG5n", "image/png"),
            image("anBlZw==", "image/jpeg"),
        ]),
        &script,
    )
    .await;
    let without_images = run(image_model, context_value(), &script).await;

    let requests = script.requests();
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        requests[0].body["state"],
        json!(["<image-1>", "<image-2>", context_value()["state"]])
    );
    assert_eq!(
        requests[0].body["assets"],
        json!({
            "<image-1>": {"type": "image", "format": "png", "data_base64": "cG5n"},
            "<image-2>": {"type": "image", "format": "jpeg", "data_base64": "anBlZw=="},
        })
    );
    assert_eq!(requests[0].headers["typesafe-danger-zone-images"], "true");
    assert_eq!(without_images.stop_reason, OneShotStopReason::Stop);
    assert_eq!(requests[1].body["state"], context_value()["state"]);
    assert!(requests[1].body.get("assets").is_none());
    assert!(
        !requests[1]
            .headers
            .contains_key("typesafe-danger-zone-images")
    );
}

#[tokio::test]
async fn rejects_image_formats_type_safe_does_not_accept_before_sending() {
    let script = json_script(json!({"answers": wire_answers()}));

    let result = run(
        model(json!({"input": ["text", "image"]})),
        with_images(vec![image("d2VicA==", "image/webp")]),
        &script,
    )
    .await;

    assert!(script.requests().is_empty());
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        result.error_message.as_deref(),
        Some("System One API accepts PNG and JPEG images for jev-latest, got image/webp")
    );
}

#[tokio::test]
async fn sends_images_to_open_router_as_image_url_parts_in_the_state() {
    let script = json_script(json!({"answers": wire_answers()}));
    let open_router = model(json!({
        "id": "typesafe/jev-1.14", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "input": ["text", "image"],
    }));

    let result = run(
        open_router,
        with_images(vec![image("cG5n", "image/png")]),
        &script,
    )
    .await;

    let request = &script.requests()[0];
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(
        request.body,
        json!({
            "model": "typesafe/jev-1.14",
            "state": [
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,cG5n"}},
                context_value()["state"],
            ],
            "questions": request.body["questions"],
        })
    );
    assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
}

#[tokio::test]
async fn sends_open_router_image_form_to_proxied_regional_and_compat_declared_endpoints() {
    let cases = [
        json!({"provider": "openrouter", "baseUrl": "https://proxy.example.com/v1"}),
        json!({"provider": "custom", "baseUrl": "https://us.openrouter.ai/api/v1"}),
        json!({
            "provider": "custom", "baseUrl": "https://proxy.example.com/v1",
            "compat": {"imageInput": "state-image-urls", "sendImageOptInHeader": false},
        }),
    ];
    for overrides in cases {
        let script = json_script(json!({"answers": wire_answers()}));
        let mut props = json!({"id": "typesafe/jev-1.14", "input": ["text", "image"]});
        for (key, value) in overrides.as_object().expect("overrides") {
            props[key] = value.clone();
        }

        let result = run(
            model(props),
            with_images(vec![image("cG5n", "image/png")]),
            &script,
        )
        .await;

        let request = &script.requests()[0];
        assert_eq!(result.stop_reason, OneShotStopReason::Stop, "{overrides}");
        assert_eq!(
            request.body["state"],
            json!([
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,cG5n"}},
                context_value()["state"],
            ])
        );
        assert!(request.body.get("assets").is_none());
        assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
    }
}

#[tokio::test]
async fn lets_compat_override_detected_image_settings_per_field() {
    let script = json_script(json!({"answers": wire_answers()}));

    run(
        model(json!({"input": ["text", "image"], "compat": {"sendImageOptInHeader": false}})),
        with_images(vec![image("cG5n", "image/png")]),
        &script,
    )
    .await;

    let request = &script.requests()[0];
    assert!(request.body.get("assets").is_some());
    assert!(!request.headers.contains_key("typesafe-danger-zone-images"));
}

#[tokio::test]
async fn merges_headers_case_insensitively_and_supports_null_suppression() {
    let script = json_script(json!({"answers": wire_answers()}));
    let with_headers =
        model(json!({"headers": {"authorization": "Bearer model", "X-Source": "model"}}));
    let mut first = classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>);
    first
        .stream
        .headers
        .insert("Authorization".into(), Some("Bearer request".into()));
    first
        .stream
        .headers
        .insert("x-source".into(), Some("request".into()));
    let mut second = classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>);
    second.stream.headers.insert("Authorization".into(), None);

    classify(
        with_headers.clone(),
        classifier_context(context_value()),
        first,
    )
    .await;
    classify(with_headers, classifier_context(context_value()), second).await;

    let requests = script.requests();
    assert_eq!(requests[0].headers["authorization"], "Bearer request");
    assert_eq!(requests[0].headers["x-source"], "request");
    assert_eq!(
        requests[0]
            .headers
            .keys()
            .filter(|name| name.eq_ignore_ascii_case("authorization"))
            .count(),
        1
    );
    assert!(!requests[1].headers.contains_key("authorization"));
}

#[tokio::test]
async fn preserves_prototype_sensitive_question_ids_in_answers() {
    let context = json!({
        "state": {},
        "questions": serde_json::from_str::<Value>(
            r#"{"__proto__":{"type":"bool","instructions":"Is this true?","criteria":{"true":"Yes","false":"No"}}}"#,
        ).expect("questions"),
    });
    let script = Script::constant(|| {
        Reply::with_status(
            200,
            r#"{"answers":{"__proto__":{"type":"noul","noul":0.75}}}"#,
        )
        .header("content-type", "application/json")
    });

    let result = run(model(json!({})), context, &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(result.answers.keys().collect::<Vec<_>>(), vec!["__proto__"]);
    assert_eq!(
        result.answers["__proto__"],
        ClassifierAnswer::Bool { probability: 0.75 }
    );
    let serialized = serde_json::to_value(&result.answers).expect("answers");
    assert_eq!(
        serialized["__proto__"],
        json!({"type": "bool", "probability": 0.75})
    );
}

#[tokio::test]
async fn reports_request_timeouts_separately_from_caller_cancellation() {
    let script = Script::constant(Reply::hang);
    let mut options = classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>);
    options.stream.timeout_ms = Some(5);
    options.max_retries = Some(0);

    let result = classify(
        model(json!({})),
        classifier_context(context_value()),
        options,
    )
    .await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert_eq!(
        result.error_message.as_deref(),
        Some("Request timed out after 5ms")
    );
}

#[tokio::test]
async fn retries_a_server_error_with_a_fresh_attempt() {
    let script = Script::new(|index, _| {
        if index == 0 {
            Reply::with_status(500, "retry").header("retry-after-ms", "0")
        } else {
            Reply::with_status(200, json!({"answers": wire_answers()}).to_string())
                .header("content-type", "application/json")
        }
    });
    let mut options = classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>);
    options.stream.timeout_ms = Some(1000);
    options.max_retries = Some(1);

    let result = classify(
        model(json!({})),
        classifier_context(context_value()),
        options,
    )
    .await;

    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    assert_eq!(script.requests().len(), 2);
}

#[tokio::test]
async fn returns_malformed_responses_as_classifier_errors() {
    let script =
        json_script(json!({"answers": {}, "usage": {"input_tokens": 10, "output_tokens": 2}}));

    let result = run(model(json!({})), context_value(), &script).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(result.answers.is_empty());
    assert!(
        result
            .error_message
            .expect("message")
            .contains("did not return an answer for category")
    );
    let usage = result.usage.expect("usage");
    assert_eq!((usage.input, usage.output), (10, 2));
}

#[tokio::test]
async fn ignores_malformed_usage() {
    let malformed = run(
        model(json!({})),
        context_value(),
        &json_script(
            json!({"answers": wire_answers(), "usage": {"input_tokens": "many", "output_tokens": 3}}),
        ),
    )
    .await;
    let without_tokens = run(
        model(json!({})),
        context_value(),
        &json_script(json!({"answers": wire_answers(), "usage": {"cost": 0.1}})),
    )
    .await;

    assert_eq!(malformed.stop_reason, OneShotStopReason::Stop);
    let usage = malformed.usage.expect("usage");
    assert_eq!((usage.input, usage.output, usage.total_tokens), (0, 3, 3));
    assert_eq!(without_tokens.stop_reason, OneShotStopReason::Stop);
    assert!(without_tokens.usage.is_none());
}

fn provider_models(provider: Arc<dyn Provider>) -> Models {
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider);
    models
}

async fn classify_through(
    models: &Models,
    model: Arc<ClassifierModel>,
    script: &Arc<Script>,
) -> ClassifierResult {
    models
        .classify(
            model,
            classifier_context(context_value()),
            classifier_options(Some("secret"), script.clone() as Arc<dyn Fetch>),
        )
        .await
}

#[tokio::test]
async fn type_safe_open_router_vercel_opencode_and_copilot_providers_serve_system_one() {
    let providers: [(Arc<dyn Provider>, &str); 5] = [
        (typesafe_provider(), "https://api.typesafe.ai/v1/systemone"),
        (
            openrouter_provider(std::sync::Arc::new(
                pixy_ai::auth::context::EmptyAuthContext,
            )),
            "https://openrouter.ai/api/v1/systemone",
        ),
        (
            vercel_ai_gateway_provider(),
            "https://ai-gateway.vercel.sh/typesafe/v1/systemone",
        ),
        (
            opencode_provider(),
            "https://opencode.ai/inference/systemone/v1/systemone",
        ),
        (
            github_copilot_provider(Arc::new(pixy_ai::auth::context::EmptyAuthContext)),
            "https://api.individual.githubcopilot.com/v1/systemone",
        ),
    ];
    for (provider, expected_url) in providers {
        let id = provider.id().to_owned();
        let catalog = provider.get_all_models().expect("models");
        let Some(AnyModel::Classifier(classifier)) = catalog.into_iter().find(|model| {
            matches!(model, AnyModel::Classifier(model) if model.api == "typesafe-system-one")
        }) else {
            panic!("{id} has no typesafe-system-one classifier model");
        };
        let models = provider_models(provider);
        let script = json_script(json!({"answers": wire_answers()}));

        let result = classify_through(&models, classifier, &script).await;

        assert_eq!(result.stop_reason, OneShotStopReason::Stop, "{id}");
        assert_eq!(script.requests()[0].url, expected_url, "{id}");
    }
}

#[tokio::test]
async fn providers_reject_classifier_apis_they_do_not_implement() {
    let models = provider_models(typesafe_provider());
    let script = json_script(json!({"answers": wire_answers()}));

    let result = classify_through(&models, model(json!({"api": "pi-decision"})), &script).await;

    assert!(script.requests().is_empty());
    assert_eq!(
        result.error_message.as_deref(),
        Some("Provider typesafe has no classifier implementation for \"pi-decision\"")
    );
}
