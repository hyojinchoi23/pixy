use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{
    classifier_shared::endpoint_url,
    json_request::{JsonPost, error_images_result, new_images_result, post_json_request},
    openrouter_images_shared::{
        fail_image_result, parse_data_url, parse_openrouter_error, parse_openrouter_image_usage,
    },
};
use crate::{
    types::{
        AnyModel, AssistantImages, ImageContent, ImageModel, ImagesContext, ImagesOptions,
        InputContent,
    },
    utils::error_body::ProviderFailure,
};

const LABEL: &str = "OpenRouter Images";

fn build_params(
    model: &ImageModel,
    context: &ImagesContext,
    options: &ImagesOptions,
) -> Result<Value, ProviderFailure> {
    let mut prompt_parts: Vec<&str> = Vec::new();
    let mut input_references: Vec<Value> = Vec::new();
    for item in &context.input {
        match item {
            InputContent::Text(text) => prompt_parts.push(&text.text),
            InputContent::Image(image) => input_references.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{};base64,{}", image.mime_type, image.data) },
            })),
        }
    }
    let prompt = prompt_parts.join("\n\n").trim().to_owned();
    if prompt.is_empty() {
        return Err(ProviderFailure::plain(
            "Image generation request requires a text prompt",
        ));
    }
    let mut params = Map::new();
    params.insert("model".into(), json!(model.id));
    params.insert("prompt".into(), json!(prompt));
    params.insert("response_format".into(), json!("b64_json"));
    if let Some(aspect_ratio) = options
        .aspect_ratio
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        params.insert("aspect_ratio".into(), json!(aspect_ratio));
    }
    if let Some(size) = options.size.as_deref().filter(|value| !value.is_empty()) {
        params.insert("resolution".into(), json!(size));
    }
    if !input_references.is_empty() {
        params.insert("input_references".into(), Value::Array(input_references));
    }
    Ok(Value::Object(params))
}

fn parse_response(
    body: &Value,
    model: &ImageModel,
    mut output: AssistantImages,
) -> AssistantImages {
    let Some(body) = body.as_object() else {
        return fail_image_result(output, "Provider returned an unexpected response".into());
    };
    if let Some(usage) = body
        .get("usage")
        .and_then(|usage| parse_openrouter_image_usage(usage, &model.cost, true))
    {
        output.usage = Some(usage);
    }
    if let Some(error) = body.get("error").and_then(parse_openrouter_error) {
        return fail_image_result(output, error);
    }
    let Some(data) = body
        .get("data")
        .and_then(Value::as_array)
        .filter(|data| !data.is_empty())
    else {
        return fail_image_result(output, "Provider returned no images".into());
    };
    let mut images = Vec::new();
    for item in data {
        let Some(b64) = item
            .get("b64_json")
            .and_then(Value::as_str)
            .filter(|b64| !b64.is_empty())
        else {
            continue;
        };
        if let Some(parsed) = parse_data_url(b64) {
            images.push(parsed);
            continue;
        }
        let media_type = item
            .get("media_type")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        if media_type.is_empty() {
            return fail_image_result(
                output,
                "Provider returned an image without a media type".into(),
            );
        }
        images.push(InputContent::Image(ImageContent {
            data: b64.to_owned(),
            mime_type: media_type.to_owned(),
        }));
    }
    if images.is_empty() {
        return fail_image_result(output, "Provider returned no inline image data".into());
    }
    output.output = images;
    output
}

pub async fn generate_images(
    model: Arc<ImageModel>,
    context: ImagesContext,
    options: ImagesOptions,
) -> AssistantImages {
    let output = new_images_result(&model);
    let result = async {
        let url = endpoint_url(&model.base_url, "images")?;
        let params = build_params(&model, &context, &options)?;
        post_json_request(
            JsonPost {
                label: LABEL,
                url: &url,
                model: &AnyModel::Image(model.clone()),
                options: &options.stream,
                max_retries: options.max_retries.unwrap_or(0),
                no_retry_statuses: &[],
            },
            params,
        )
        .await
    }
    .await;
    match result {
        Ok(body) => parse_response(&body, &model, output),
        Err(failure) => error_images_result(output, &options.stream, failure.format(None)),
    }
}
