use std::{future::Future, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::StreamExt;
use rand::Rng;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    api::openai_responses_shared::json_stringify,
    models::calculate_cost_with,
    types::{AnyModel, ModelCost, StreamOptions, Usage, UsageCost},
    utils::{
        error_body::ProviderFailure,
        http::{Fetch, HttpBody, HttpHeaders, HttpRequest, apply_headers, fetch_for_options},
        identity::get_identity_headers_for,
        provider_retry::server_delay,
    },
};

const DEFAULT_MAX_RETRY_DELAY_MS: f64 = 60_000.0;

pub(crate) fn finite_non_negative(value: Option<&Value>) -> f64 {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number >= 0.0)
        .unwrap_or(0.0)
}

pub(crate) fn http_failure(
    label: &str,
    status: u16,
    headers: &HttpHeaders,
    body: String,
) -> ProviderFailure {
    ProviderFailure {
        message: format!("{label} returned {status}"),
        status: Some(status),
        headers: Some(
            headers
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
                .collect(),
        ),
        body,
        retryable_shape: true,
    }
}

fn timeout_failure(timeout_ms: u64) -> ProviderFailure {
    ProviderFailure {
        retryable_shape: true,
        ..ProviderFailure::plain(format!("Request timed out after {timeout_ms}ms"))
    }
}

pub(crate) async fn read_body(body: Option<HttpBody>) -> Result<Vec<u8>, ProviderFailure> {
    let mut bytes = Vec::new();
    if let Some(mut body) = body {
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk.map_err(ProviderFailure::from)?);
        }
    }
    Ok(bytes)
}

pub(crate) fn json_request(url: &str, headers: HttpHeaders, payload: &Value) -> HttpRequest {
    HttpRequest {
        method: "POST".into(),
        url: url.to_owned(),
        headers,
        body: payload.clone(),
        body_bytes: Some(Bytes::from(json_stringify(payload))),
    }
}

pub(crate) fn resolve_fetch(options: &StreamOptions) -> Result<Arc<dyn Fetch>, ProviderFailure> {
    match &options.fetch {
        Some(fetch) => Ok(fetch.clone()),
        None => Ok(Arc::new(fetch_for_options(options)?)),
    }
}

pub(crate) struct RetryPolicy<'a> {
    pub max_retries: u32,
    pub max_retry_delay_ms: Option<u64>,
    pub signal: Option<&'a CancellationToken>,
    pub timeout_ms: Option<u64>,
    pub no_retry_statuses: &'a [u16],
}

fn header_value<'a>(failure: &'a ProviderFailure, name: &str) -> Option<&'a str> {
    failure
        .headers
        .as_ref()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn is_retryable(failure: &ProviderFailure) -> bool {
    match header_value(failure, "x-should-retry") {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    match failure.status {
        None => true,
        Some(status) => matches!(status, 408 | 409 | 429) || status >= 500,
    }
}

fn retry_delay_ms(
    failure: &ProviderFailure,
    retry_index: u32,
    max_retry_delay_ms: Option<u64>,
) -> Result<f64, ProviderFailure> {
    let server = failure.headers.as_ref().and_then(server_delay);
    let Some(delay) = server else {
        let exponential = (0.5 * 2_f64.powi(retry_index.min(30) as i32)).min(8.0) * 1000.0;
        return Ok(exponential * (1.0 - rand::rng().random::<f64>() * 0.25));
    };
    let max_delay = max_retry_delay_ms.map_or(DEFAULT_MAX_RETRY_DELAY_MS, |max| max as f64);
    if max_delay > 0.0 && delay > max_delay {
        return Err(ProviderFailure::plain(format!(
            "Server requested {}s retry delay (max: {}s). {}",
            (delay / 1000.0).ceil(),
            (max_delay / 1000.0).ceil(),
            failure.message
        )));
    }
    Ok(delay)
}

async fn sleep_or_abort(
    delay_ms: f64,
    signal: Option<&CancellationToken>,
) -> Result<(), ProviderFailure> {
    let sleep = tokio::time::sleep(Duration::from_millis(delay_ms.max(0.0) as u64));
    match signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => Err(ProviderFailure::aborted()),
            () = sleep => Ok(()),
        },
        None => {
            sleep.await;
            Ok(())
        }
    }
}

async fn attempt_with_timeout<T>(
    policy: &RetryPolicy<'_>,
    work: impl Future<Output = Result<T, ProviderFailure>>,
) -> Result<T, ProviderFailure> {
    let timed = async {
        match policy.timeout_ms {
            Some(timeout_ms) => tokio::time::timeout(Duration::from_millis(timeout_ms), work)
                .await
                .unwrap_or_else(|_| Err(timeout_failure(timeout_ms))),
            None => work.await,
        }
    };
    match policy.signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => Err(ProviderFailure::aborted()),
            result = timed => result,
        },
        None => timed.await,
    }
}

pub(crate) async fn retry_provider_request<T, Fut>(
    policy: &RetryPolicy<'_>,
    mut request: impl FnMut() -> Fut,
) -> Result<T, ProviderFailure>
where
    Fut: Future<Output = Result<T, ProviderFailure>>,
{
    let mut remaining = policy.max_retries;
    loop {
        let failure = match attempt_with_timeout(policy, request()).await {
            Ok(value) => return Ok(value),
            Err(failure) => failure,
        };
        if policy.signal.is_some_and(CancellationToken::is_cancelled) {
            return Err(ProviderFailure::aborted());
        }
        if remaining == 0 || !failure.retryable_shape || !is_retryable(&failure) {
            return Err(failure);
        }
        if failure
            .status
            .is_some_and(|status| policy.no_retry_statuses.contains(&status))
        {
            return Err(failure);
        }
        let retry_index = policy.max_retries - remaining;
        remaining -= 1;
        let delay = retry_delay_ms(&failure, retry_index, policy.max_retry_delay_ms)?;
        sleep_or_abort(delay, policy.signal).await?;
    }
}

pub(crate) struct JsonPost<'a> {
    pub label: &'a str,
    pub url: &'a str,
    pub model: &'a AnyModel,
    pub options: &'a StreamOptions,
    pub max_retries: u32,
    pub no_retry_statuses: &'a [u16],
}

pub(crate) async fn post_json_request(
    request: JsonPost<'_>,
    body: Value,
) -> Result<Value, ProviderFailure> {
    let JsonPost {
        label,
        url,
        model,
        options,
        max_retries,
        no_retry_statuses,
    } = request;
    let api_key = options
        .api_key
        .as_deref()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            ProviderFailure::plain(format!("No API key for provider: {}", model.provider()))
        })?;
    let mut payload = body;
    if let Some(hooks) = &options.hooks {
        hooks.on_request_payload(&mut payload, model).await?;
    }
    let fetch = resolve_fetch(options)?;
    let policy = RetryPolicy {
        max_retries,
        max_retry_delay_ms: options.max_retry_delay_ms,
        signal: options.signal.as_ref(),
        timeout_ms: options.timeout_ms,
        no_retry_statuses,
    };
    retry_provider_request(&policy, || async {
        let mut headers = HttpHeaders::new();
        apply_headers(
            &mut headers,
            get_identity_headers_for(model.provider(), model.base_url(), &options.identity),
        )?;
        headers.insert("authorization".into(), format!("Bearer {api_key}"));
        headers.insert("content-type".into(), "application/json".into());
        apply_headers(&mut headers, model.headers().clone())?;
        apply_headers(&mut headers, options.headers.clone())?;
        let response = fetch.fetch(&json_request(url, headers, &payload)).await?;
        if let Some(hooks) = &options.hooks {
            hooks.on_request_response(&response.info, model).await?;
        }
        let status = response.info.status;
        let bytes = read_body(response.body).await?;
        if !(200..300).contains(&status) {
            return Err(http_failure(
                label,
                status,
                &response.info.headers,
                String::from_utf8_lossy(&bytes).into_owned(),
            ));
        }
        serde_json::from_slice(&bytes).map_err(|error| ProviderFailure::plain(error.to_string()))
    })
    .await
}

pub(crate) fn parse_pi_usage(value: &Value, cost: &ModelCost) -> Option<Usage> {
    let object = value.as_object()?;
    let has_tokens = object.get("input").is_some_and(Value::is_number)
        || object.get("output").is_some_and(Value::is_number);
    let raw_cost = object.get("cost").and_then(Value::as_object);
    let has_provider_cost = raw_cost.is_some_and(|raw| {
        raw.get("total")
            .and_then(Value::as_f64)
            .is_some_and(f64::is_finite)
    });
    if !has_tokens && !has_provider_cost {
        return None;
    }
    let count = |name: &str| finite_non_negative(object.get(name)) as i64;
    let optional = |name: &str| {
        object
            .get(name)
            .and_then(Value::as_f64)
            .filter(|number| number.is_finite() && *number >= 0.0)
            .map(|number| number as i64)
    };
    let input = count("input");
    let output = count("output");
    let cache_read = count("cacheRead");
    let cache_write = count("cacheWrite");
    let total_tokens = optional("totalTokens").unwrap_or(input + output + cache_read + cache_write);
    let mut usage = Usage {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h: None,
        reasoning: optional("reasoning"),
        image_output: optional("imageOutput"),
        total_tokens,
        cost: UsageCost::default(),
    };
    match raw_cost.filter(|_| has_provider_cost) {
        Some(raw) => {
            let part = |name: &str| finite_non_negative(raw.get(name));
            usage.cost = UsageCost {
                input: part("input"),
                output: part("output"),
                cache_read: part("cacheRead"),
                cache_write: part("cacheWrite"),
                total: part("total"),
                total_from_provider: raw.get("totalFromProvider").and_then(Value::as_bool),
            };
        }
        None => usage.cost = calculate_cost_with(cost, &usage),
    }
    Some(usage)
}

pub(crate) fn new_images_result(model: &crate::types::ImageModel) -> crate::types::AssistantImages {
    crate::types::AssistantImages {
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        output: Vec::new(),
        response_id: None,
        usage: None,
        stop_reason: crate::types::ImagesStopReason::Stop,
        error_message: None,
        timestamp: crate::utils::event_stream::now_ms(),
    }
}

pub(crate) fn error_images_result(
    mut result: crate::types::AssistantImages,
    options: &StreamOptions,
    message: String,
) -> crate::types::AssistantImages {
    result.output = Vec::new();
    result.stop_reason = if options
        .signal
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
    {
        crate::types::ImagesStopReason::Aborted
    } else {
        crate::types::ImagesStopReason::Error
    };
    result.error_message = Some(message);
    result
}
