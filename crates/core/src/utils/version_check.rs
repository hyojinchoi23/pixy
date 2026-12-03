use std::{cmp::Ordering, time::Duration};

use semver::Version;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{
    management_http::{FetchError, FetchRequest, FetchRetryOptions, Fetcher, fetch_with_retry},
    pi_user_agent::get_pi_user_agent,
    text::trim_js,
};
use crate::core::session_environment::SessionEnvironment;

const LATEST_VERSION_URL: &str = "https://pi.dev/api/latest-version";
const DEFAULT_VERSION_CHECK_TIMEOUT: Duration = Duration::from_millis(10_000);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatestPiRelease {
    pub version: String,
    pub package_name: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct LatestReleaseOptions {
    pub timeout: Option<Duration>,
    pub retry: bool,
}

/// Include useful errno details hidden behind the generic "fetch failed" error.
pub fn format_version_check_error(error: &FetchError) -> String {
    let root_message = error.message.clone();
    let causes: Vec<&FetchError> = match error.cause.as_deref() {
        Some(cause) if !cause.errors.is_empty() || cause.name == "AggregateError" => {
            cause.errors.iter().collect()
        }
        Some(cause) => vec![cause],
        None => Vec::new(),
    };
    let mut codes: Vec<&str> = Vec::new();
    for code in causes.iter().filter_map(|cause| cause.code.as_deref()) {
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    if !codes.is_empty() {
        return format!("{root_message} ({})", codes.join(", "));
    }
    match causes.iter().find(|cause| !cause.message.is_empty()) {
        Some(cause) => format!("{root_message} (cause: {})", cause.message),
        None => root_message,
    }
}

fn valid_version(text: &str) -> Option<Version> {
    let trimmed = trim_js(text);
    Version::parse(trimmed.strip_prefix('v').unwrap_or(trimmed)).ok()
}

pub fn compare_package_versions(left_version: &str, right_version: &str) -> Option<Ordering> {
    let left = valid_version(left_version)?;
    let right = valid_version(right_version)?;
    Some(left.cmp_precedence(&right))
}

pub fn is_newer_package_version(candidate_version: &str, current_version: &str) -> bool {
    match compare_package_versions(candidate_version, current_version) {
        Some(ordering) => ordering.is_gt(),
        None => trim_js(candidate_version) != trim_js(current_version),
    }
}

fn non_empty_trimmed(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let trimmed = trim_js(text);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub async fn get_latest_pi_release(
    fetcher: &dyn Fetcher,
    environment: &SessionEnvironment,
    current_version: &str,
    options: &LatestReleaseOptions,
) -> Result<Option<LatestPiRelease>, FetchError> {
    if environment
        .env("PI_OFFLINE")
        .is_some_and(|value| !value.is_empty())
    {
        return Ok(None);
    }
    let request = FetchRequest {
        url: LATEST_VERSION_URL.into(),
        headers: vec![
            ("User-Agent".into(), get_pi_user_agent(current_version)),
            ("accept".into(), "application/json".into()),
        ],
        ..FetchRequest::default()
    };
    let retry = FetchRetryOptions {
        max_retries: Some(if options.retry { 2.0 } else { 0.0 }),
        timeout: Some(options.timeout.unwrap_or(DEFAULT_VERSION_CHECK_TIMEOUT)),
        ..FetchRetryOptions::default()
    };
    let response = fetch_with_retry(fetcher, request, None::<&CancellationToken>, &retry).await?;
    if !response.ok() {
        return Ok(None);
    }
    let data = response.json().await?;
    let Some(version) = data
        .get("version")
        .and_then(Value::as_str)
        .map(trim_js)
        .filter(|version| !version.is_empty())
    else {
        return Ok(None);
    };
    Ok(Some(LatestPiRelease {
        version: version.to_owned(),
        package_name: non_empty_trimmed(data.get("packageName")),
        note: non_empty_trimmed(data.get("note")),
    }))
}

pub async fn get_latest_pi_version(
    fetcher: &dyn Fetcher,
    environment: &SessionEnvironment,
    current_version: &str,
    options: &LatestReleaseOptions,
) -> Result<Option<String>, FetchError> {
    Ok(
        get_latest_pi_release(fetcher, environment, current_version, options)
            .await?
            .map(|release| release.version),
    )
}

pub async fn check_for_new_pi_version(
    fetcher: &dyn Fetcher,
    environment: &SessionEnvironment,
    current_version: &str,
) -> Option<LatestPiRelease> {
    if environment
        .env("PI_SKIP_VERSION_CHECK")
        .is_some_and(|value| !value.is_empty())
    {
        return None;
    }
    let release = get_latest_pi_release(
        fetcher,
        environment,
        current_version,
        &LatestReleaseOptions::default(),
    )
    .await
    .ok()??;
    is_newer_package_version(&release.version, current_version).then_some(release)
}
