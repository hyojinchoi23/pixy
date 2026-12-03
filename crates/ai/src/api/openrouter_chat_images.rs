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
        AnyModel, AssistantImages, ImageModel, ImageOutputModality, ImagesContext, ImagesOptions,
        InputContent, TextContent,
    },
    utils::{
        error_body::ProviderFailure, openrouter_finish_reason::read_openrouter_native_finish_reason,
    },
};

const LABEL: &str = "OpenRouter Images";

fn build_chat_params(
    model: &ImageModel,
    context: &ImagesContext,
    options: &ImagesOptions,
) -> Value {
    let content: Vec<Value> = context
        .input
        .iter()
        .map(|item| match item {
            InputContent::Text(text) => json!({ "type": "text", "text": text.text }),
            InputContent::Image(image) => json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{};base64,{}", image.mime_type, image.data) },
            }),
        })
        .collect();
    let mut image_config = Map::new();
    if let Some(aspect_ratio) = options
        .aspect_ratio
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        image_config.insert("aspect_ratio".into(), json!(aspect_ratio));
    }
    if let Some(size) = options.size.as_deref().filter(|value| !value.is_empty()) {
        image_config.insert("image_size".into(), json!(size));
    }
    let modalities = if model.output.contains(&ImageOutputModality::Text) {
        json!(["image", "text"])
    } else {
        json!(["image"])
    };
    let mut params = Map::new();
    params.insert("model".into(), json!(model.id));
    params.insert(
        "messages".into(),
        json!([{ "role": "user", "content": content }]),
    );
    params.insert("stream".into(), json!(false));
    params.insert("modalities".into(), modalities);
    if !image_config.is_empty() {
        params.insert("image_config".into(), Value::Object(image_config));
    }
    Value::Object(params)
}

fn parse_chat_response(
    body: &Value,
    model: &ImageModel,
    mut output: AssistantImages,
) -> AssistantImages {
    let Some(body) = body.as_object() else {
        return fail_image_result(output, "Provider returned an unexpected response".into());
    };
    if let Some(id) = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        output.response_id = Some(id.to_owned());
    }
    if let Some(usage) = body
        .get("usage")
        .and_then(|usage| parse_openrouter_image_usage(usage, &model.cost, false))
    {
        output.usage = Some(usage);
    }
    let null = Value::Null;
    let body_error = parse_openrouter_error(body.get("error").unwrap_or(&null));
    let choice = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .filter(|choice| choice.is_object());
    let Some(choice) = choice else {
        return fail_image_result(
            output,
            body_error.unwrap_or_else(|| "Provider returned no choices".into()),
        );
    };
    if let Some(error) = parse_openrouter_error(&choice["error"]).or(body_error) {
        return fail_image_result(output, error);
    }
    if let Some(finish_reason) = choice["finish_reason"]
        .as_str()
        .filter(|reason| !reason.is_empty() && !matches!(*reason, "stop" | "end"))
    {
        let message = match read_openrouter_native_finish_reason(choice) {
            Some(native) if native != finish_reason => {
                format!("Provider finish_reason: {finish_reason} (native_finish_reason: {native})")
            }
            _ => format!("Provider finish_reason: {finish_reason}"),
        };
        return fail_image_result(output, message);
    }
    let message = &choice["message"];
    if let Some(content) = message["content"].as_str().filter(|text| !text.is_empty()) {
        output
            .output
            .push(InputContent::Text(TextContent::from(content)));
    }
    if let Some(images) = message["images"].as_array() {
        for image in images {
            if !image.is_object() {
                continue;
            }
            let url = match &image["image_url"] {
                Value::String(url) => Some(url.as_str()),
                Value::Object(object) => object.get("url").and_then(Value::as_str),
                _ => None,
            };
            if let Some(url) = url.filter(|url| !url.is_empty())
                && let Some(parsed) = parse_data_url(url)
            {
                output.output.push(parsed);
            }
        }
    }
    output
}

pub async fn generate_images(
    model: Arc<ImageModel>,
    context: ImagesContext,
    options: ImagesOptions,
) -> AssistantImages {
    let output = new_images_result(&model);
    let result = async {
        let url = endpoint_url(&model.base_url, "chat/completions")?;
        let params = build_chat_params(&model, &context, &options);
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
        Ok(body) => parse_chat_response(&body, &model, output),
        Err(failure) => error_images_result(
            output,
            &options.stream,
            ProviderFailure::format(&failure, None),
        ),
    }
}
