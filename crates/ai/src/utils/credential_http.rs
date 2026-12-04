use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::types::{StreamError, StreamErrorKind};

use super::{
    http::{Fetch, HttpHeaders, HttpRequest},
    provider_retry::abortable,
};

pub(crate) struct Reply {
    pub status: u16,
    pub headers: HttpHeaders,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

pub(crate) fn request(
    method: &str,
    url: &str,
    headers: HttpHeaders,
    body: Option<Bytes>,
) -> HttpRequest {
    HttpRequest {
        method: method.into(),
        url: url.into(),
        headers,
        body: Value::Null,
        body_bytes: Some(body.unwrap_or_default()),
    }
}

pub(crate) fn form(pairs: &[(&str, &str)]) -> Bytes {
    Bytes::from(
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs.iter().copied())
            .finish(),
    )
}

pub(crate) async fn collect(
    fetch: &dyn Fetch,
    request: &HttpRequest,
    signal: Option<&CancellationToken>,
    timeout: Option<Duration>,
) -> Result<Reply, StreamError> {
    let operation = async {
        let mut response = fetch.fetch(request).await?;
        let mut body = Vec::new();
        if let Some(stream) = &mut response.body {
            while let Some(chunk) = stream.next().await {
                body.extend_from_slice(&chunk?);
            }
        }
        Ok::<_, StreamError>(Reply {
            status: response.info.status,
            headers: response.info.headers,
            body,
        })
    };
    let limited = async {
        match timeout {
            Some(limit) => tokio::time::timeout(limit, operation).await.map_err(|_| {
                StreamError::named("TimeoutError", "Request timed out")
                    .with_kind(StreamErrorKind::Timeout)
            })?,
            None => operation.await,
        }
    };
    abortable(signal, limited).await?
}

pub(crate) fn absolutize(
    path: PathBuf,
    working_dir: Option<&Path>,
    label: &str,
) -> Result<PathBuf, StreamError> {
    if path.is_absolute() {
        return Ok(path);
    }
    match working_dir.filter(|dir| dir.is_absolute()) {
        Some(dir) => Ok(dir.join(path)),
        None => Err(StreamError::new(format!(
            "{label} must be an absolute path: relative credential paths are resolved against the session working directory, which is not available here"
        ))),
    }
}

pub(crate) fn resolve_session_path(
    value: &str,
    home: Option<&str>,
    working_dir: Option<&Path>,
    label: &str,
) -> Result<PathBuf, StreamError> {
    if let Some(relative) = value.strip_prefix('~')
        && (relative.is_empty() || relative.starts_with(std::path::is_separator))
    {
        let home = home.filter(|home| !home.is_empty()).ok_or_else(|| {
            StreamError::new(format!("{label} uses ~ but no home directory is available"))
        })?;
        let expanded = Path::new(home).join(relative.trim_start_matches(std::path::is_separator));
        return absolutize(expanded, working_dir, label);
    }
    absolutize(PathBuf::from(value), working_dir, label)
}

pub(crate) fn valid_host_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub(crate) fn error_code(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 64
                && code
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        })
        .map(str::to_owned)
}
