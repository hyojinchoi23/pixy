use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use reqwest::StatusCode;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use url::form_urlencoded;

use crate::{
    auth::{
        helpers::cancelable,
        types::{AuthError, AuthErrorKind, AuthResultValue},
    },
    utils::http::{Fetch, HttpHeaders, HttpRequest},
};

pub(crate) struct HttpReply {
    pub status: u16,
    pub headers: HttpHeaders,
    pub body: String,
}

impl HttpReply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json(&self) -> Result<Value, serde_json::Error> {
        serde_json::from_str(&self.body)
    }

    pub fn json_object(&self) -> Option<Map<String, Value>> {
        match self.json() {
            Ok(Value::Object(map)) => Some(map),
            _ => None,
        }
    }

    pub fn status_text(&self) -> &'static str {
        StatusCode::from_u16(self.status)
            .ok()
            .and_then(|status| status.canonical_reason())
            .unwrap_or_default()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub(crate) fn describe_body(body: &str) -> String {
    let format = if body.trim().is_empty() {
        "empty"
    } else if serde_json::from_str::<Value>(body).is_ok() {
        "json"
    } else {
        "text"
    };
    format!("body_len={}; body_format={format}", body.len())
}

pub(crate) fn describe_error_body(body: &str) -> String {
    let code = serde_json::from_str::<Value>(body).ok().and_then(|value| {
        value["error"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    });
    match code {
        Some(code) => format!("error={code}; {}", describe_body(body)),
        None => describe_body(body),
    }
}

pub(crate) fn safe_code(value: Option<&str>) -> Option<String> {
    crate::utils::credential_http::error_code(value)
}

pub(crate) fn body_code_suffix(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| safe_code(value["error"].as_str()))
        .map_or_else(String::new, |code| format!(": {code}"))
}

pub(crate) fn headers(pairs: &[(&str, &str)]) -> HttpHeaders {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

pub(crate) fn form_body(pairs: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().copied())
        .finish()
}

pub(crate) fn form_request(
    method: &str,
    url: &str,
    mut extra: HttpHeaders,
    pairs: &[(&str, &str)],
) -> HttpRequest {
    extra.insert(
        "content-type".into(),
        "application/x-www-form-urlencoded".into(),
    );
    HttpRequest {
        method: method.into(),
        url: url.into(),
        headers: extra,
        body: Value::Null,
        body_bytes: Some(Bytes::from(form_body(pairs))),
    }
}

pub(crate) fn json_request(
    method: &str,
    url: &str,
    mut extra: HttpHeaders,
    body: Value,
) -> HttpRequest {
    extra.insert("content-type".into(), "application/json".into());
    HttpRequest {
        method: method.into(),
        url: url.into(),
        headers: extra,
        body,
        body_bytes: None,
    }
}

pub(crate) fn get_request(url: &str, extra: HttpHeaders) -> HttpRequest {
    HttpRequest {
        method: "GET".into(),
        url: url.into(),
        headers: extra,
        body: Value::Null,
        body_bytes: Some(Bytes::new()),
    }
}

pub(crate) async fn send(
    fetch: &dyn Fetch,
    request: &HttpRequest,
    signal: &CancellationToken,
    timeout: Option<Duration>,
) -> AuthResultValue<HttpReply> {
    let operation = async {
        let mut response = fetch.fetch(request).await.map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        let status = response.info.status;
        let mut body = Vec::new();
        if let Some(stream) = &mut response.body {
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => body.extend_from_slice(&chunk),
                    Err(error) if (200..300).contains(&status) => {
                        return Err(AuthError::with_cause(
                            AuthErrorKind::OAuth,
                            error.message.clone(),
                            error,
                        ));
                    }
                    Err(_) => {
                        body.clear();
                        break;
                    }
                }
            }
        }
        Ok(HttpReply {
            status,
            headers: response.info.headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    };
    cancelable(signal, async {
        match timeout {
            Some(limit) => tokio::time::timeout(limit, operation)
                .await
                .unwrap_or_else(|_| {
                    Err(AuthError::new(
                        AuthErrorKind::Timeout,
                        "The operation was aborted due to timeout",
                    ))
                }),
            None => operation.await,
        }
    })
    .await
}

pub(crate) fn random_uuid() -> String {
    let mut bytes = rand::random::<[u8; 16]>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub(crate) fn trusted_url_string(value: Option<&Value>) -> Option<String> {
    super::trusted_url::trusted_http_url(value?.as_str()?).map(|url| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::describe_error_body;

    #[test]
    fn error_body_keeps_only_standard_oauth_fields() {
        let body =
            r#"{"error":"invalid_grant","error_description":"expired","refresh_token":"SECRET"}"#;
        let text = describe_error_body(body);
        assert_eq!(
            text,
            format!(
                "error=invalid_grant; body_len={}; body_format=json",
                body.len()
            )
        );
        assert!(!text.contains("SECRET"));
        assert!(!text.contains("expired"));
        assert_eq!(
            describe_error_body(r#"{"refresh_token":"SECRET"}"#),
            "body_len=26; body_format=json"
        );
        assert_eq!(
            describe_error_body("SECRET"),
            "body_len=6; body_format=text"
        );
    }
}
