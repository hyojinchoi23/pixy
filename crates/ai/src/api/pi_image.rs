use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{
    classifier_shared::endpoint_url,
    json_request::{
        JsonPost, error_images_result, new_images_result, parse_pi_usage, post_json_request,
    },
};
use crate::{
    types::{
        AnyModel, AssistantImages, ImageModel, ImagesContext, ImagesOptions, ImagesOutputContent,
        InputContent, InputModality, TextContent,
    },
    utils::error_body::ProviderFailure,
};

const LABEL: &str = "Pi Image";
const API: &str = "pi-image";
const DEFAULT_RETRIES: u32 = 2;

fn parse_output(value: Option<&Value>) -> Result<Vec<ImagesOutputContent>, ProviderFailure> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} returned an unexpected response"
        )));
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let Some(item) = item.as_object() else {
                return Err(ProviderFailure::plain(format!(
                    "{LABEL} returned an invalid output block at index {index}"
                )));
            };
            match item.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = item.get("text").and_then(Value::as_str).ok_or_else(|| {
                        ProviderFailure::plain(format!(
                            "{LABEL} returned an invalid text block at index {index}"
                        ))
                    })?;
                    Ok(InputContent::Text(TextContent::from(text)))
                }
                Some("image") => {
                    let field = |name: &str| {
                        item.get(name)
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                    };
                    let (Some(data), Some(mime_type)) = (field("data"), field("mimeType")) else {
                        return Err(ProviderFailure::plain(format!(
                            "{LABEL} returned an invalid image block at index {index}"
                        )));
                    };
                    Ok(InputContent::Image(crate::types::ImageContent {
                        data: data.to_owned(),
                        mime_type: mime_type.to_owned(),
                    }))
                }
                _ => Err(ProviderFailure::plain(format!(
                    "{LABEL} returned an unknown output block type at index {index}"
                ))),
            }
        })
        .collect()
}

fn request_body(model: &ImageModel, context: &ImagesContext, options: &ImagesOptions) -> Value {
    let mut wire_options = Map::new();
    if let Some(aspect_ratio) = &options.aspect_ratio {
        wire_options.insert("aspectRatio".into(), json!(aspect_ratio));
    }
    if let Some(size) = &options.size {
        wire_options.insert("size".into(), json!(size));
    }
    if let Some(session_id) = &options.stream.session_id {
        wire_options.insert("sessionId".into(), json!(session_id));
    }
    if let Some(metadata) = &options.metadata {
        wire_options.insert("metadata".into(), Value::Object(metadata.clone()));
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert(
        "context".into(),
        json!({ "input": serde_json::to_value(&context.input).unwrap_or_default() }),
    );
    if !wire_options.is_empty() {
        body.insert("options".into(), Value::Object(wire_options));
    }
    Value::Object(body)
}

async fn run(
    model: &Arc<ImageModel>,
    context: &ImagesContext,
    options: &ImagesOptions,
    output: &mut AssistantImages,
) -> Result<(), ProviderFailure> {
    if model.api != API {
        return Err(ProviderFailure::plain(format!(
            "Unsupported image API: {}",
            model.api
        )));
    }
    let has_input_images = context
        .input
        .iter()
        .any(|item| matches!(item, InputContent::Image(_)));
    if has_input_images && !model.input.contains(&InputModality::Image) {
        return Err(ProviderFailure::plain(format!(
            "{LABEL} model {} does not support image input",
            model.id
        )));
    }
    let url = endpoint_url(&model.base_url, "image")?;
    let body = post_json_request(
        JsonPost {
            label: LABEL,
            url: &url,
            model: &AnyModel::Image(model.clone()),
            options: &options.stream,
            max_retries: options.max_retries.unwrap_or(DEFAULT_RETRIES),
            no_retry_statuses: &[],
        },
        request_body(model, context, options),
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
    output.output = parse_output(body.get("output"))?;
    Ok(())
}

pub async fn generate_images(
    model: Arc<ImageModel>,
    context: ImagesContext,
    options: ImagesOptions,
) -> AssistantImages {
    let mut output = new_images_result(&model);
    match run(&model, &context, &options, &mut output).await {
        Ok(()) => output,
        Err(failure) => error_images_result(
            output,
            &options.stream,
            failure.format(Some(&format!("{LABEL} error"))),
        ),
    }
}
