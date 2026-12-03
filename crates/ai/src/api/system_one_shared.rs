use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::classifier_shared::{
    fail_result, new_result, parse_classifier_usage, post_classifier_request, required_number,
};
use crate::{
    types::{
        ClassifierAnswer, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierQuestion, ClassifierResult, ImageContent, InputModality,
    },
    utils::{
        error_body::ProviderFailure,
        openrouter_cost::{apply_openrouter_reported_cost, is_openrouter_target},
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SystemOneImageInput {
    Assets,
    Images,
    StateImageUrls,
}

impl SystemOneImageInput {
    fn from_compat(value: &str) -> Option<Self> {
        match value {
            "assets" => Some(Self::Assets),
            "images" => Some(Self::Images),
            "state-image-urls" => Some(Self::StateImageUrls),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ResolvedSystemOneCompat {
    pub image_input: SystemOneImageInput,
    pub send_image_opt_in_header: bool,
}

#[derive(Clone, Debug)]
pub struct SystemOneWireRequest {
    pub state: Value,
    pub questions: Map<String, Value>,
    pub assets: Option<Map<String, Value>>,
    pub images: Option<Vec<String>>,
}

impl SystemOneWireRequest {
    pub fn into_map(self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("state".into(), self.state);
        map.insert("questions".into(), Value::Object(self.questions));
        if let Some(assets) = self.assets {
            map.insert("assets".into(), Value::Object(assets));
        }
        if let Some(images) = self.images {
            map.insert("images".into(), json!(images));
        }
        map
    }
}

pub trait SystemOneTransport: Send + Sync {
    fn api(&self) -> &str;
    fn label(&self) -> &str;
    fn detect_compat(&self, model: &ClassifierModel) -> ResolvedSystemOneCompat;
    fn url(&self, model: &ClassifierModel) -> Result<String, ProviderFailure>;
    fn payload(&self, model: &ClassifierModel, request: SystemOneWireRequest) -> Value;
    fn output(&self, body: &Value) -> Result<Map<String, Value>, ProviderFailure>;
}

const MAX_DATA_URL_IMAGES: usize = 4;

fn probabilities(
    label: &str,
    value: Option<&Value>,
    id: &str,
) -> Result<IndexMap<String, f64>, ProviderFailure> {
    let Some(object) = value.and_then(Value::as_object) else {
        return Err(ProviderFailure::plain(format!(
            "{label} returned invalid probabilities for {id}"
        )));
    };
    object
        .iter()
        .map(|(key, probability)| {
            Ok((
                key.clone(),
                required_number(
                    label,
                    Some(probability),
                    &format!("probability for {id}.{key}"),
                )?,
            ))
        })
        .collect()
}

fn parse_answers(
    label: &str,
    value: Option<&Value>,
    context: &ClassifierContext,
) -> Result<IndexMap<String, ClassifierAnswer>, ProviderFailure> {
    let Some(value) = value.and_then(Value::as_object) else {
        return Err(ProviderFailure::plain(format!(
            "{label} returned an unexpected response"
        )));
    };
    let mut answers = IndexMap::new();
    for (id, question) in &context.questions {
        let Some(answer) = value.get(id).and_then(Value::as_object) else {
            return Err(ProviderFailure::plain(format!(
                "{label} did not return an answer for {id}"
            )));
        };
        let kind = answer.get("type").and_then(Value::as_str);
        let parsed = match question {
            ClassifierQuestion::Choice { .. } => {
                let (Some("choice"), Some(choice)) =
                    (kind, answer.get("choice").and_then(Value::as_str))
                else {
                    return Err(ProviderFailure::plain(format!(
                        "{label} did not return a choice answer for {id}"
                    )));
                };
                ClassifierAnswer::Choice {
                    choice: choice.to_owned(),
                    probabilities: probabilities(label, answer.get("probabilities"), id)?,
                    confidence: required_number(
                        label,
                        answer.get("confidence"),
                        &format!("confidence for {id}"),
                    )?,
                }
            }
            ClassifierQuestion::Score { .. } => {
                if kind != Some("score") {
                    return Err(ProviderFailure::plain(format!(
                        "{label} did not return a score answer for {id}"
                    )));
                }
                ClassifierAnswer::Score {
                    score: required_number(label, answer.get("score"), &format!("score for {id}"))?,
                    confidence: required_number(
                        label,
                        answer.get("confidence"),
                        &format!("confidence for {id}"),
                    )?,
                }
            }
            ClassifierQuestion::Bool { .. } => {
                if kind != Some("noul") {
                    return Err(ProviderFailure::plain(format!(
                        "{label} did not return a bool answer for {id}"
                    )));
                }
                ClassifierAnswer::Bool {
                    probability: required_number(
                        label,
                        answer.get("noul"),
                        &format!("probability for {id}"),
                    )?,
                }
            }
        };
        answers.insert(id.clone(), parsed);
    }
    Ok(answers)
}

fn asset_format(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpeg"),
        _ => None,
    }
}

fn data_url(image: &ImageContent) -> String {
    format!("data:{};base64,{}", image.mime_type, image.data)
}

fn add_images(
    label: &str,
    model: &ClassifierModel,
    input: SystemOneImageInput,
    images: &[ImageContent],
    request: &mut SystemOneWireRequest,
) -> Result<(), ProviderFailure> {
    match input {
        SystemOneImageInput::Images => {
            if images.len() > MAX_DATA_URL_IMAGES {
                return Err(ProviderFailure::plain(format!(
                    "{label} accepts at most {MAX_DATA_URL_IMAGES} images for {}, got {}",
                    model.id,
                    images.len()
                )));
            }
            let mut urls = Vec::with_capacity(images.len());
            for image in images {
                if !matches!(
                    image.mime_type.as_str(),
                    "image/png" | "image/jpeg" | "image/webp"
                ) {
                    return Err(ProviderFailure::plain(format!(
                        "{label} accepts PNG, JPEG, and WebP images for {}, got {}",
                        model.id, image.mime_type
                    )));
                }
                urls.push(data_url(image));
            }
            request.images = Some(urls);
        }
        SystemOneImageInput::StateImageUrls => {
            let mut state: Vec<Value> = images
                .iter()
                .map(
                    |image| json!({ "type": "image_url", "image_url": { "url": data_url(image) } }),
                )
                .collect();
            state.push(std::mem::take(&mut request.state));
            request.state = Value::Array(state);
        }
        SystemOneImageInput::Assets => {
            let mut assets = Map::new();
            for (index, image) in images.iter().enumerate() {
                let format = asset_format(&image.mime_type).ok_or_else(|| {
                    ProviderFailure::plain(format!(
                        "{label} accepts PNG and JPEG images for {}, got {}",
                        model.id, image.mime_type
                    ))
                })?;
                assets.insert(
                    format!("<image-{}>", index + 1),
                    json!({ "type": "image", "format": format, "data_base64": image.data }),
                );
            }
            let mut state: Vec<Value> = assets.keys().map(|name| json!(name)).collect();
            state.push(std::mem::take(&mut request.state));
            request.state = Value::Array(state);
            request.assets = Some(assets);
        }
    }
    Ok(())
}

fn wire_request(context: &ClassifierContext) -> SystemOneWireRequest {
    let questions = context
        .questions
        .iter()
        .map(|(id, question)| {
            let mut wire = serde_json::to_value(question).unwrap_or_default();
            if matches!(question, ClassifierQuestion::Bool { .. }) {
                wire["type"] = json!("noul");
            }
            (id.clone(), wire)
        })
        .collect();
    SystemOneWireRequest {
        state: Value::Object(context.state.clone()),
        questions,
        assets: None,
        images: None,
    }
}

fn compat_image_input(model: &ClassifierModel) -> Option<SystemOneImageInput> {
    model
        .compat
        .as_ref()?
        .get("imageInput")?
        .as_str()
        .and_then(SystemOneImageInput::from_compat)
}

fn compat_opt_in_header(model: &ClassifierModel) -> Option<bool> {
    model
        .compat
        .as_ref()?
        .get("sendImageOptInHeader")?
        .as_bool()
}

async fn run(
    transport: &dyn SystemOneTransport,
    model: &Arc<ClassifierModel>,
    context: &ClassifierContext,
    options: &ClassifierOptions,
    output: &mut ClassifierResult,
) -> Result<(), ProviderFailure> {
    let label = transport.label();
    if model.api != transport.api() {
        return Err(ProviderFailure::plain(format!(
            "Unsupported classifier API: {}",
            model.api
        )));
    }
    let mut request = wire_request(context);
    let mut request_options = options.clone();
    let images = context.images.as_deref().unwrap_or_default();
    if !images.is_empty() {
        if !model.input.contains(&InputModality::Image) {
            return Err(ProviderFailure::plain(format!(
                "{label} does not support image input for {}",
                model.id
            )));
        }
        let detected = transport.detect_compat(model);
        let image_input = compat_image_input(model).unwrap_or(detected.image_input);
        add_images(label, model, image_input, images, &mut request)?;
        if compat_opt_in_header(model).unwrap_or(detected.send_image_opt_in_header) {
            let mut headers = crate::types::ProviderHeaders::new();
            headers.insert("TypeSafe-Danger-Zone-Images".into(), Some("true".into()));
            headers.extend(options.stream.headers.clone());
            request_options.stream.headers = headers;
        }
    }
    let url = transport.url(model)?;
    let payload = transport.payload(model, request);
    let body = post_classifier_request(label, &url, model, payload, &request_options, &[]).await?;
    let result = transport.output(&body)?;
    if let Some(id) = result
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        output.response_id = Some(id.to_owned());
    }
    if let Some(reported) = result.get("usage")
        && let Some(mut usage) = parse_classifier_usage(reported, &model.cost)
    {
        if is_openrouter_target(&model.provider, &model.base_url) {
            apply_openrouter_reported_cost(&mut usage, reported);
        }
        output.usage = Some(usage);
    }
    output.answers = parse_answers(label, result.get("answers"), context)?;
    Ok(())
}

pub async fn classify_system_one(
    transport: &dyn SystemOneTransport,
    model: Arc<ClassifierModel>,
    context: ClassifierContext,
    options: ClassifierOptions,
) -> ClassifierResult {
    let mut output = new_result(&model);
    match run(transport, &model, &context, &options, &mut output).await {
        Ok(()) => output,
        Err(failure) => fail_result(
            output,
            &options,
            failure.format(Some(&format!("{} error", transport.label()))),
        ),
    }
}
