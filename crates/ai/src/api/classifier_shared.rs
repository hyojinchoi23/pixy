use std::sync::Arc;

use serde_json::Value;

use super::json_request::{JsonPost, post_json_request};
use crate::{
    models::calculate_cost_with,
    types::{
        AnyModel, ClassifierModel, ClassifierOptions, ClassifierResult, ClassifierStopReason,
        ModelCost, Usage, UsageCost,
    },
    utils::{error_body::ProviderFailure, event_stream::now_ms},
};

pub(crate) const DEFAULT_CLASSIFIER_RETRIES: u32 = 2;

pub(crate) fn required_number(
    label: &str,
    value: Option<&Value>,
    field: &str,
) -> Result<f64, ProviderFailure> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
        .ok_or_else(|| ProviderFailure::plain(format!("{label} returned an invalid {field}")))
}

pub(crate) fn new_result(model: &ClassifierModel) -> ClassifierResult {
    ClassifierResult {
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        answers: Default::default(),
        usage: None,
        response_id: None,
        stop_reason: ClassifierStopReason::Stop,
        error_message: None,
        timestamp: now_ms(),
    }
}

pub(crate) fn fail_result(
    mut result: ClassifierResult,
    options: &ClassifierOptions,
    message: String,
) -> ClassifierResult {
    result.answers = Default::default();
    result.stop_reason = if options
        .stream
        .signal
        .as_ref()
        .is_some_and(|signal| signal.is_cancelled())
    {
        ClassifierStopReason::Aborted
    } else {
        ClassifierStopReason::Error
    };
    result.error_message = Some(message);
    result
}

pub(crate) async fn post_classifier_request(
    label: &str,
    url: &str,
    model: &Arc<ClassifierModel>,
    body: Value,
    options: &ClassifierOptions,
    no_retry_statuses: &[u16],
) -> Result<Value, ProviderFailure> {
    post_json_request(
        JsonPost {
            label,
            url,
            model: &AnyModel::Classifier(model.clone()),
            options: &options.stream,
            max_retries: options.max_retries.unwrap_or(DEFAULT_CLASSIFIER_RETRIES),
            no_retry_statuses,
        },
        body,
    )
    .await
}

pub(crate) fn token_count(value: Option<&Value>) -> i64 {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number > 0.0)
        .map_or(0, |number| number as i64)
}

pub(crate) fn parse_classifier_usage(value: &Value, cost: &ModelCost) -> Option<Usage> {
    let object = value.as_object()?;
    if !object.contains_key("input_tokens") && !object.contains_key("output_tokens") {
        return None;
    }
    let total_input = token_count(object.get("input_tokens"));
    let output = token_count(object.get("output_tokens"));
    let details = object
        .get("input_tokens_details")
        .and_then(Value::as_object);
    let cache_read =
        token_count(details.and_then(|details| details.get("cached_tokens"))).min(total_input);
    let cache_write = token_count(details.and_then(|details| details.get("cache_write_tokens")))
        .min(total_input - cache_read);
    let mut usage = Usage {
        input: total_input - cache_read - cache_write,
        output,
        cache_read,
        cache_write,
        cache_write_1h: None,
        reasoning: None,
        image_output: None,
        total_tokens: total_input + output,
        cost: UsageCost::default(),
    };
    usage.cost = calculate_cost_with(cost, &usage);
    Some(usage)
}

pub(crate) fn endpoint_url(base_url: &str, path: &str) -> Result<String, ProviderFailure> {
    let base = format!("{}/", base_url.trim_end_matches('/'));
    url::Url::parse(&base)
        .and_then(|base| base.join(path))
        .map(String::from)
        .map_err(|_| ProviderFailure::plain("Invalid URL"))
}

pub(crate) fn image_value(image: &crate::types::ImageContent) -> Value {
    serde_json::json!({ "type": "image", "data": image.data, "mimeType": image.mime_type })
}

pub(crate) fn supports_images(model: &ClassifierModel) -> bool {
    model.input.contains(&crate::types::InputModality::Image)
}
