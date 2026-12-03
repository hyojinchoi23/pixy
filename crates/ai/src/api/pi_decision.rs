use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::{
    classifier_shared::{
        endpoint_url, fail_result, image_value, new_result, post_classifier_request,
        required_number, supports_images,
    },
    json_request::parse_pi_usage,
};
use crate::{
    types::{
        ClassifierAnswer, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierQuestion, ClassifierResult,
    },
    utils::error_body::ProviderFailure,
};

const LABEL: &str = "Pi Decision";
const API: &str = "pi-decision";

fn required_unit_interval(value: Option<&Value>, field: &str) -> Result<f64, ProviderFailure> {
    let number = required_number(LABEL, value, field)?;
    if !(0.0..=1.0).contains(&number) {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned out-of-range {field}: {number}"
        )));
    }
    Ok(number)
}

fn parse_probabilities(
    value: Option<&Value>,
    id: &str,
    criteria: &IndexMap<String, String>,
) -> Result<IndexMap<String, f64>, ProviderFailure> {
    let Some(object) = value.and_then(Value::as_object) else {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned invalid probabilities for {id}"
        )));
    };
    object
        .iter()
        .map(|(choice, probability)| {
            if !criteria.contains_key(choice) {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} returned unknown choice \"{choice}\" in probabilities for {id}"
                )));
            }
            Ok((
                choice.clone(),
                required_unit_interval(
                    Some(probability),
                    &format!("probability for {id}.{choice}"),
                )?,
            ))
        })
        .collect()
}

fn parse_answer(
    id: &str,
    question: &ClassifierQuestion,
    answer: &Value,
) -> Result<ClassifierAnswer, ProviderFailure> {
    let Some(answer) = answer.as_object() else {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned an invalid answer for {id}"
        )));
    };
    let kind = answer.get("type").and_then(Value::as_str);
    match question {
        ClassifierQuestion::Choice { criteria, .. } => {
            let choice = answer.get("choice").and_then(Value::as_str);
            let (Some("choice"), Some(choice)) = (kind, choice) else {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} did not return a choice answer for {id}"
                )));
            };
            if !criteria.contains_key(choice) {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} returned unknown choice \"{choice}\" for {id}"
                )));
            }
            Ok(ClassifierAnswer::Choice {
                choice: choice.to_owned(),
                probabilities: parse_probabilities(answer.get("probabilities"), id, criteria)?,
                confidence: required_unit_interval(
                    answer.get("confidence"),
                    &format!("confidence for {id}"),
                )?,
            })
        }
        ClassifierQuestion::Score { criteria, .. } => {
            if kind != Some("score") {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} did not return a score answer for {id}"
                )));
            }
            let score = required_number(LABEL, answer.get("score"), &format!("score for {id}"))?;
            let max_score = criteria.len().saturating_sub(1) as f64;
            if score < 0.0 || score > max_score {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} returned out-of-range score for {id}: {score}"
                )));
            }
            Ok(ClassifierAnswer::Score {
                score,
                confidence: required_unit_interval(
                    answer.get("confidence"),
                    &format!("confidence for {id}"),
                )?,
            })
        }
        ClassifierQuestion::Bool { .. } => {
            if kind != Some("bool") {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} did not return a bool answer for {id}"
                )));
            }
            Ok(ClassifierAnswer::Bool {
                probability: required_unit_interval(
                    answer.get("probability"),
                    &format!("probability for {id}"),
                )?,
            })
        }
    }
}

fn parse_answers(
    value: Option<&Value>,
    context: &ClassifierContext,
) -> Result<IndexMap<String, ClassifierAnswer>, ProviderFailure> {
    let Some(object) = value.and_then(Value::as_object) else {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned an unexpected response"
        )));
    };
    context
        .questions
        .iter()
        .map(|(id, question)| {
            let Some(answer) = object.get(id) else {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} did not return an answer for {id}"
                )));
            };
            Ok((id.clone(), parse_answer(id, question, answer)?))
        })
        .collect()
}

fn request_body(
    model: &ClassifierModel,
    context: &ClassifierContext,
    session_id: Option<&str>,
) -> Value {
    let images = context.images.as_deref().unwrap_or_default();
    let mut wire_context = Map::new();
    wire_context.insert("state".into(), Value::Object(context.state.clone()));
    if !images.is_empty() {
        wire_context.insert(
            "images".into(),
            Value::Array(images.iter().map(image_value).collect()),
        );
    }
    wire_context.insert(
        "questions".into(),
        serde_json::to_value(&context.questions).unwrap_or_default(),
    );
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert("context".into(), Value::Object(wire_context));
    if let Some(session_id) = session_id {
        body.insert("options".into(), json!({ "sessionId": session_id }));
    }
    Value::Object(body)
}

async fn run(
    model: &Arc<ClassifierModel>,
    context: &ClassifierContext,
    options: &ClassifierOptions,
    output: &mut ClassifierResult,
) -> Result<(), ProviderFailure> {
    if model.api != API {
        return Err(ProviderFailure::plain(format!(
            "Unsupported classifier API: {}",
            model.api
        )));
    }
    let images = context.images.as_deref().unwrap_or_default();
    if !images.is_empty() && !supports_images(model) {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} model {} does not support image input",
            model.id
        )));
    }
    let url = endpoint_url(&model.base_url, "decision")?;
    let body = post_classifier_request(
        LABEL,
        &url,
        model,
        request_body(model, context, options.stream.session_id.as_deref()),
        options,
        &[],
    )
    .await?;
    let Some(body) = body.as_object() else {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned an unexpected response"
        )));
    };
    if let Some(id) = body
        .get("responseId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        output.response_id = Some(id.to_owned());
    }
    if let Some(usage) = body
        .get("usage")
        .and_then(|usage| parse_pi_usage(usage, &model.cost))
    {
        output.usage = Some(usage);
    }
    output.answers = parse_answers(body.get("answers"), context)?;
    Ok(())
}

pub async fn classify(
    model: Arc<ClassifierModel>,
    context: ClassifierContext,
    options: ClassifierOptions,
) -> ClassifierResult {
    let mut output = new_result(&model);
    match run(&model, &context, &options, &mut output).await {
        Ok(()) => output,
        Err(failure) => fail_result(
            output,
            &options,
            failure.format(Some(&format!("{LABEL} error"))),
        ),
    }
}
