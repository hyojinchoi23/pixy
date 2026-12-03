use std::{collections::BTreeMap, pin::Pin};

use bytes::Bytes;
use futures::{Stream, StreamExt, future::BoxFuture};
use serde::Serialize;
use serde_json::Value;

use crate::types::{ProviderHeaders, StreamError};

pub type HttpHeaders = BTreeMap<String, String>;
pub type HttpBody = Pin<Box<dyn Stream<Item = Result<Bytes, StreamError>> + Send>>;

#[derive(Clone, Debug, Serialize)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: HttpHeaders,
    pub body: Value,
    #[serde(skip)]
    pub body_bytes: Option<Bytes>,
}

#[derive(Clone, Debug)]
pub struct HttpResponseInfo {
    pub status: u16,
    pub headers: HttpHeaders,
}

pub struct HttpResponse {
    pub info: HttpResponseInfo,
    pub body: Option<HttpBody>,
}

pub trait Fetch: Send + Sync {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>>;
}

const BODY_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

pub struct ReqwestFetch {
    client: reqwest::Client,
}

impl ReqwestFetch {
    pub fn new() -> Result<Self, StreamError> {
        Self::build(reqwest::redirect::Policy::default())
    }

    pub fn without_redirects() -> Result<Self, StreamError> {
        Self::build(reqwest::redirect::Policy::none())
    }

    fn build(redirect: reqwest::redirect::Policy) -> Result<Self, StreamError> {
        reqwest::Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(redirect)
            .read_timeout(BODY_IDLE_TIMEOUT)
            .build()
            .map(|client| Self { client })
            .map_err(connection_error)
    }
}

impl Fetch for ReqwestFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(request.method.as_bytes())
                .map_err(|error| StreamError::new(error.to_string()))?;
            let body = request
                .body_bytes
                .clone()
                .unwrap_or_else(|| Bytes::from(request.body.to_string()));
            let mut builder = self.client.request(method, &request.url).body(body);
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            let response = builder.send().await.map_err(connection_error)?;
            let status = response.status().as_u16();
            let mut headers = HttpHeaders::new();
            for (name, value) in response.headers() {
                let value = String::from_utf8_lossy(value.as_bytes());
                headers
                    .entry(name.to_string())
                    .and_modify(|existing| {
                        existing.push_str(", ");
                        existing.push_str(&value);
                    })
                    .or_insert_with(|| value.into_owned());
            }
            let body = (!matches!(status, 204 | 205 | 304)).then(|| {
                let stream = response
                    .bytes_stream()
                    .map(|chunk| chunk.map_err(connection_error));
                Box::pin(stream) as HttpBody
            });
            Ok(HttpResponse {
                info: HttpResponseInfo { status, headers },
                body,
            })
        })
    }
}

fn connection_error(error: reqwest::Error) -> StreamError {
    use std::error::Error;

    if error.is_timeout() {
        return StreamError::named("APIConnectionTimeoutError", "Request timed out.");
    }

    let mut detail = error.source();
    for _ in 0..4 {
        let Some(next) = detail.and_then(Error::source) else {
            break;
        };
        detail = Some(next);
    }
    StreamError::named(
        "APIConnectionError",
        detail.map_or_else(
            || format!("Connection error.: {error}"),
            |source| format!("Connection error.: {source}"),
        ),
    )
}

pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 600_000;

pub(crate) fn sdk_headers(api_key: &str, timeout: u64) -> HttpHeaders {
    HttpHeaders::from([
        ("accept".into(), "application/json".into()),
        ("authorization".into(), format!("Bearer {api_key}")),
        ("user-agent".into(), "OpenAI/JS 7.59.0".into()),
        ("x-stainless-retry-count".into(), "0".into()),
        ("x-stainless-timeout".into(), (timeout / 1000).to_string()),
    ])
}

pub(crate) fn apply_headers(
    headers: &mut HttpHeaders,
    defaults: ProviderHeaders,
) -> Result<(), StreamError> {
    for (name, value) in defaults {
        let normalized = reqwest::header::HeaderName::try_from(&name).map_err(|_| {
            StreamError::named(
                "TypeError",
                format!("Header name must be a valid HTTP token [\"{name}\"]"),
            )
        })?;
        let name = normalized.as_str();
        if let Some(value) = value {
            let value = value.trim_matches([' ', '\t', '\r', '\n']);
            if value.bytes().any(|byte| matches!(byte, 0 | b'\r' | b'\n')) {
                return Err(StreamError::named(
                    "TypeError",
                    format!("Invalid value for header \"{name}\""),
                ));
            }
            headers.insert(name.to_owned(), value.to_owned());
        } else {
            headers.remove(name);
        }
    }
    Ok(())
}

pub(crate) fn build_sdk_url(base: &str, path: &str) -> Result<String, StreamError> {
    let append_path = |base: &str| format!("{}/{path}", base.strip_suffix('/').unwrap_or(base));
    let invalid = || StreamError::named("TypeError", "Invalid URL");
    let mut url = if base.contains('?') {
        let mut base = reqwest::Url::parse(base).map_err(|_| invalid())?;
        let query: indexmap::IndexMap<_, _> = base.query_pairs().into_owned().collect();
        base.set_query(None);
        base.set_fragment(None);
        let mut url = reqwest::Url::parse(&append_path(base.as_str())).map_err(|_| invalid())?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    } else {
        reqwest::Url::parse(&append_path(base)).map_err(|_| invalid())?
    };
    url.set_fragment(None);
    Ok(url.into())
}
