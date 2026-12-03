use std::{collections::HashMap, sync::Arc};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::{
    classifier_shared::{
        endpoint_url, fail_result, new_result, parse_classifier_usage, post_classifier_request,
        required_number,
    },
    openai_responses_shared::json_stringify,
};
use crate::{
    types::{
        ClassifierAnswer, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierQuestion, ClassifierResult,
    },
    utils::error_body::ProviderFailure,
};

const LABEL: &str = "OpenAI Decisions";
const API: &str = "openai-decisions";
const MAX_IMAGES: usize = 128;
const NO_RETRY_STATUSES: [u16; 1] = [504];

fn predicate_instructions(instructions: &str, true_text: &str, false_text: &str) -> String {
    let meanings: Vec<String> = [
        (!true_text.is_empty()).then(|| format!("True means: {true_text}")),
        (!false_text.is_empty()).then(|| format!("False means: {false_text}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if meanings.is_empty() {
        instructions.to_owned()
    } else {
        format!("{instructions}\n\n{}", meanings.join("\n"))
    }
}

fn wire_question(name: &str, question: &ClassifierQuestion) -> Value {
    match question {
        ClassifierQuestion::Choice {
            instructions,
            criteria,
        } => {
            let choices: Vec<Value> = criteria
                .iter()
                .map(|(value, description)| {
                    if description.is_empty() {
                        json!({ "value": value })
                    } else {
                        json!({ "value": value, "description": description })
                    }
                })
                .collect();
            json!({ "type": "choice", "name": name, "instructions": instructions, "choices": choices })
        }
        ClassifierQuestion::Score {
            instructions,
            criteria,
        } => {
            let levels: Vec<Value> = criteria
                .iter()
                .map(|label| json!({ "label": label }))
                .collect();
            json!({ "type": "score", "name": name, "instructions": instructions, "levels": levels })
        }
        ClassifierQuestion::Bool {
            instructions,
            criteria,
        } => json!({
            "type": "predicate",
            "name": name,
            "instructions": predicate_instructions(instructions, &criteria.r#true, &criteria.r#false),
        }),
    }
}

fn wire_input(context: &ClassifierContext) -> Result<Value, ProviderFailure> {
    let state = json_stringify(&Value::Object(context.state.clone()));
    let images = context.images.as_deref().unwrap_or_default();
    if images.is_empty() {
        return Ok(Value::String(state));
    }
    if images.len() > MAX_IMAGES {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} accepts at most {MAX_IMAGES} images, got {}",
            images.len()
        )));
    }
    let mut content = vec![json!({ "type": "input_text", "text": state })];
    content.extend(images.iter().map(|image| {
        json!({
            "type": "input_image",
            "image_url": format!("data:{};base64,{}", image.mime_type, image.data),
        })
    }));
    Ok(json!([{ "role": "user", "content": content }]))
}

fn choice_probabilities(
    value: Option<&Value>,
    id: &str,
) -> Result<IndexMap<String, f64>, ProviderFailure> {
    let invalid =
        || ProviderFailure::plain(format!("{LABEL} returned invalid probabilities for {id}"));
    let entries = value.and_then(Value::as_array).ok_or_else(invalid)?;
    entries
        .iter()
        .map(|entry| {
            let entry = entry.as_object().ok_or_else(invalid)?;
            let value = entry
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            Ok((
                value.to_owned(),
                required_number(
                    LABEL,
                    entry.get("probability"),
                    &format!("probability for {id}.{value}"),
                )?,
            ))
        })
        .collect()
}

fn parse_answer(
    id: &str,
    question: &ClassifierQuestion,
    answer: &Map<String, Value>,
) -> Result<ClassifierAnswer, ProviderFailure> {
    let kind = answer.get("type").and_then(Value::as_str);
    if kind == Some("refusal") {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} refused to answer {id}"
        )));
    }
    match question {
        ClassifierQuestion::Choice { .. } => {
            let (Some("choice"), Some(choice)) =
                (kind, answer.get("choice").and_then(Value::as_str))
            else {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} did not return a choice answer for {id}"
                )));
            };
            Ok(ClassifierAnswer::Choice {
                choice: choice.to_owned(),
                probabilities: choice_probabilities(answer.get("probabilities"), id)?,
                confidence: required_number(
                    LABEL,
                    answer.get("confidence"),
                    &format!("confidence for {id}"),
                )?,
            })
        }
        ClassifierQuestion::Score { .. } => {
            if kind != Some("score") {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} did not return a score answer for {id}"
                )));
            }
            Ok(ClassifierAnswer::Score {
                score: required_number(LABEL, answer.get("score"), &format!("score for {id}"))?,
                confidence: required_number(
                    LABEL,
                    answer.get("confidence"),
                    &format!("confidence for {id}"),
                )?,
            })
        }
        ClassifierQuestion::Bool { .. } => {
            if kind != Some("predicate") {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} did not return a predicate answer for {id}"
                )));
            }
            Ok(ClassifierAnswer::Bool {
                probability: required_number(
                    LABEL,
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
    let Some(entries) = value.and_then(Value::as_array) else {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned an unexpected response"
        )));
    };
    let mut by_name: HashMap<&str, &Map<String, Value>> = HashMap::new();
    for entry in entries {
        if let Some(entry) = entry.as_object()
            && let Some(name) = entry.get("name").and_then(Value::as_str)
        {
            by_name.insert(name, entry);
        }
    }
    context
        .questions
        .iter()
        .map(|(id, question)| {
            let answer = by_name.get(id.as_str()).ok_or_else(|| {
                ProviderFailure::plain(format!("{LABEL} did not return an answer for {id}"))
            })?;
            Ok((id.clone(), parse_answer(id, question, answer)?))
        })
        .collect()
}

fn error_message(failure: &ProviderFailure) -> String {
    if failure.status == Some(504) {
        return format!(
            "{LABEL} error (504): the request timed out at the gateway. Very large inputs (above roughly 600K tokens) currently exceed its time limit."
        );
    }
    failure.format(Some(&format!("{LABEL} error")))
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
    let url = endpoint_url(&model.base_url, "decisions")?;
    let questions: Vec<Value> = context
        .questions
        .iter()
        .map(|(id, question)| wire_question(id, question))
        .collect();
    let body = post_classifier_request(
        LABEL,
        &url,
        model,
        json!({ "model": model.id, "input": wire_input(context)?, "questions": questions }),
        options,
        &NO_RETRY_STATUSES,
    )
    .await?;
    let Some(body) = body.as_object() else {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned an unexpected response"
        )));
    };
    if let Some(usage) = body
        .get("usage")
        .and_then(|usage| parse_classifier_usage(usage, &model.cost))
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
        Err(failure) => fail_result(output, &options, error_message(&failure)),
    }
}
