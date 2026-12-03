use serde_json::Value;

use super::json_request::finite_non_negative;
use crate::{
    models::calculate_cost_with,
    types::{
        AssistantImages, ImageContent, ImagesOutputContent, ImagesStopReason, InputContent,
        ModelCost, Usage, UsageCost,
    },
    utils::openrouter_cost::apply_openrouter_reported_cost,
};

pub(crate) fn fail_image_result(mut output: AssistantImages, message: String) -> AssistantImages {
    output.stop_reason = ImagesStopReason::Error;
    output.error_message = Some(message);
    output
}

pub(crate) fn parse_openrouter_error(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    if let Some(message) = object
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        return Some(message.to_owned());
    }
    let code = match object.get("code")? {
        Value::String(code) => code.trim().to_owned(),
        Value::Number(code) => code.to_string(),
        _ => return None,
    };
    (!code.is_empty()).then(|| format!("Provider error ({code})"))
}

pub(crate) fn parse_data_url(value: &str) -> Option<ImagesOutputContent> {
    let rest = value.strip_prefix("data:")?;
    let (mime_type, rest) = rest.split_once(';')?;
    let data = rest.strip_prefix("base64,")?;
    let line_break = |character: char| matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    if mime_type.is_empty()
        || data.is_empty()
        || data.contains(line_break)
        || mime_type.contains(line_break)
    {
        return None;
    }
    Some(InputContent::Image(ImageContent {
        data: data.to_owned(),
        mime_type: mime_type.to_owned(),
    }))
}

pub(crate) fn parse_openrouter_image_usage(
    value: &Value,
    cost: &ModelCost,
    allow_direct_cost_without_byok: bool,
) -> Option<Usage> {
    let object = value.as_object()?;
    let prompt_tokens = finite_non_negative(object.get("prompt_tokens"));
    let prompt_details = object
        .get("prompt_tokens_details")
        .and_then(Value::as_object);
    let reported_cached = finite_non_negative(prompt_details.and_then(|d| d.get("cached_tokens")));
    let cache_write = finite_non_negative(prompt_details.and_then(|d| d.get("cache_write_tokens")));
    let cache_read = if cache_write > 0.0 {
        (reported_cached - cache_write).max(0.0)
    } else {
        reported_cached
    };
    let input = (prompt_tokens - cache_read - cache_write).max(0.0);
    let output = finite_non_negative(object.get("completion_tokens"));
    let completion_details = object
        .get("completion_tokens_details")
        .and_then(Value::as_object);
    let image_tokens = completion_details
        .and_then(|d| d.get("image_tokens"))
        .and_then(Value::as_f64)
        .filter(|tokens| tokens.is_finite() && *tokens >= 0.0);
    let mut usage = Usage {
        input: input as i64,
        output: output as i64,
        cache_read: cache_read as i64,
        cache_write: cache_write as i64,
        cache_write_1h: None,
        reasoning: Some(finite_non_negative(
            completion_details.and_then(|d| d.get("reasoning_tokens")),
        ) as i64),
        image_output: image_tokens.map(|tokens| tokens as i64),
        total_tokens: (input + output + cache_read + cache_write)
            .max(finite_non_negative(object.get("total_tokens"))) as i64,
        cost: UsageCost::default(),
    };
    usage.cost = calculate_cost_with(cost, &usage);
    if object.get("is_byok").is_some_and(Value::is_boolean) {
        apply_openrouter_reported_cost(&mut usage, value);
    } else if allow_direct_cost_without_byok
        && let Some(reported) = object
            .get("cost")
            .and_then(Value::as_f64)
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
    {
        usage.cost.total = reported;
        usage.cost.total_from_provider = Some(true);
    }
    Some(usage)
}
