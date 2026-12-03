use std::{collections::BTreeMap, pin::Pin, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{Stream, StreamExt, future::BoxFuture};
use percent_encoding::percent_decode;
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

const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq)]
struct NoProxyEntry {
    hostname: String,
    port: u32,
    wildcard: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct ProxyConfig {
    http: Option<reqwest::Url>,
    https: Option<reqwest::Url>,
    no_proxy: Vec<NoProxyEntry>,
}

#[derive(Clone, Default, PartialEq)]
pub struct HttpConfig {
    pub proxy: ProxyConfig,
    pub idle_timeout_ms: Option<u64>,
    pub extra_ca_der: Arc<Vec<Vec<u8>>>,
}

fn redacted(url: &Option<reqwest::Url>) -> Option<String> {
    url.as_ref().map(|url| {
        let mut shown = url.clone();
        if !shown.username().is_empty() {
            let _ = shown.set_username("***");
        }
        if shown.password().is_some() {
            let _ = shown.set_password(Some("***"));
        }
        shown.to_string()
    })
}

impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProxyConfig")
            .field("http", &redacted(&self.http))
            .field("https", &redacted(&self.https))
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}

impl std::fmt::Debug for HttpConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpConfig")
            .field("proxy", &self.proxy)
            .field("idle_timeout_ms", &self.idle_timeout_ms)
            .field("extra_ca_count", &self.extra_ca_der.len())
            .finish()
    }
}

fn parse_proxy_url(raw: &str) -> Result<reqwest::Url, StreamError> {
    reqwest::Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        .ok_or_else(|| StreamError::named("TypeError", "Invalid proxy URL"))
}

fn parse_no_proxy(value: &str) -> Vec<NoProxyEntry> {
    let strip_brackets = |text: &str| {
        text.strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .filter(|inner| !inner.is_empty())
            .unwrap_or(text)
            .to_owned()
    };
    value
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let parse_port = |text: &str| {
                (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| text.parse::<u32>().unwrap_or(u32::MAX))
            };
            let bracketed_port = entry.strip_prefix('[').and_then(|rest| {
                let (host, port) = rest.split_once("]:")?;
                let port = parse_port(port)?;
                (!host.is_empty()).then(|| (host.to_owned(), port))
            });
            let (hostname, port) = bracketed_port.unwrap_or_else(|| {
                let unbracketed = strip_brackets(entry);
                let split = (unbracketed.matches(':').count() == 1)
                    .then(|| unbracketed.split_once(':'))
                    .flatten()
                    .and_then(|(host, port)| {
                        let port = parse_port(port)?;
                        (!host.is_empty()).then(|| (host.to_owned(), port))
                    });
                split.unwrap_or((unbracketed, 0))
            });
            let wildcard = entry.starts_with('*');
            let hostname = hostname
                .strip_prefix("*.")
                .or_else(|| hostname.strip_prefix('.'))
                .unwrap_or(&hostname);
            let hostname = match hostname.strip_suffix('.') {
                Some(trimmed) if !trimmed.is_empty() => trimmed,
                _ => hostname,
            };
            NoProxyEntry {
                hostname: hostname.to_lowercase(),
                port,
                wildcard,
            }
        })
        .collect()
}

pub fn parse_pem_certificates(pem: &str) -> Vec<Vec<u8>> {
    use base64::Engine;

    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut certificates = Vec::new();
    let mut rest = pem;
    while let Some(start) = rest.find(BEGIN) {
        let after = &rest[start + BEGIN.len()..];
        let Some(end) = after.find(END) else {
            break;
        };
        let body: String = after[..end]
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body) {
            certificates.push(der);
        }
        rest = &after[end + END.len()..];
    }
    certificates
}

pub struct ExtraCaLoad {
    pub certificates: Vec<Vec<u8>>,
    pub warning: Option<String>,
}

pub fn load_extra_ca(path: Option<&str>, cwd: Option<&std::path::Path>) -> ExtraCaLoad {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return ExtraCaLoad {
            certificates: Vec::new(),
            warning: None,
        };
    };
    let resolved = match cwd {
        Some(cwd) => cwd.join(path),
        None => std::path::PathBuf::from(path),
    };
    let (certificates, reason) = match std::fs::read_to_string(&resolved) {
        Ok(text) => {
            let certificates = parse_pem_certificates(&text);
            let reason = certificates
                .is_empty()
                .then(|| "no certificates found".to_owned());
            (certificates, reason)
        }
        Err(error) => (Vec::new(), Some(error.to_string())),
    };
    ExtraCaLoad {
        certificates,
        warning: reason.map(|reason| {
            format!("Warning: Ignoring extra certs from `{path}`, load failed: {reason}")
        }),
    }
}

#[derive(Default)]
pub struct ExtraCa {
    loaded: std::sync::OnceLock<Arc<Vec<Vec<u8>>>>,
    warning: std::sync::OnceLock<String>,
    loads: std::sync::atomic::AtomicUsize,
}

impl ExtraCa {
    pub fn get(&self, path: Option<&str>, cwd: Option<&std::path::Path>) -> Arc<Vec<Vec<u8>>> {
        self.loaded
            .get_or_init(|| {
                self.loads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let load = load_extra_ca(path, cwd);
                if let Some(warning) = load.warning {
                    let _ = self.warning.set(warning);
                }
                Arc::new(load.certificates)
            })
            .clone()
    }

    pub fn warning(&self) -> Option<String> {
        self.warning.get().cloned()
    }

    pub fn load_count(&self) -> usize {
        self.loads.load(std::sync::atomic::Ordering::Relaxed)
    }
}

pub fn resolve_http_config(
    setting: Option<&str>,
    idle_timeout_ms: Option<u64>,
    env: &dyn Fn(&str) -> Option<String>,
    extra_ca_der: Arc<Vec<Vec<u8>>>,
) -> Result<HttpConfig, StreamError> {
    Ok(HttpConfig {
        proxy: ProxyConfig::resolve(setting, env)?,
        idle_timeout_ms,
        extra_ca_der,
    })
}

pub fn resolve_http_config_loading_ca(
    setting: Option<&str>,
    idle_timeout_ms: Option<u64>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<HttpConfig, StreamError> {
    let extra_ca =
        Arc::new(load_extra_ca(env("NODE_EXTRA_CA_CERTS").as_deref(), None).certificates);
    resolve_http_config(setting, idle_timeout_ms, env, extra_ca)
}

impl HttpConfig {
    pub fn client_builder(&self) -> reqwest::ClientBuilder {
        let mut builder = reqwest::Client::builder().use_rustls_tls().no_proxy();
        for der in self.extra_ca_der.iter() {
            if let Ok(certificate) = reqwest::Certificate::from_der(der) {
                builder = builder.add_root_certificate(certificate);
            }
        }
        match self.idle_timeout_ms {
            Some(0) => {}
            Some(ms) => builder = builder.read_timeout(Duration::from_millis(ms)),
            None => builder = builder.read_timeout(BODY_IDLE_TIMEOUT),
        }
        if !self.proxy.is_empty() {
            let proxy = self.proxy.clone();
            builder = builder.proxy(reqwest::Proxy::custom(move |url| {
                proxy.proxy_for(url).map(proxy_url_for_reqwest)
            }));
        }
        builder
    }
}

impl ProxyConfig {
    pub fn resolve(
        setting: Option<&str>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, StreamError> {
        let setting = setting
            .map(|value| value.trim_matches(char::is_whitespace))
            .filter(|value| !value.is_empty());
        let pick = |lower: &str, upper: &str| {
            env(lower)
                .or_else(|| env(upper))
                .or_else(|| setting.map(str::to_owned))
                .filter(|value| !value.is_empty())
        };
        let http = pick("http_proxy", "HTTP_PROXY")
            .map(|raw| parse_proxy_url(&raw))
            .transpose()?;
        let https = match pick("https_proxy", "HTTPS_PROXY") {
            Some(raw) => Some(parse_proxy_url(&raw)?),
            None => http.clone(),
        };
        let no_proxy = parse_no_proxy(
            &env("no_proxy")
                .or_else(|| env("NO_PROXY"))
                .unwrap_or_default(),
        );
        Ok(Self {
            http,
            https,
            no_proxy,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.http.is_none() && self.https.is_none()
    }

    pub fn proxy_for(&self, url: &reqwest::Url) -> Option<&reqwest::Url> {
        let proxy = if url.scheme() == "https" {
            self.https.as_ref()
        } else {
            self.http.as_ref()
        }?;
        let host = url.host_str()?;
        let host = host
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(host)
            .to_lowercase();
        let host = match host.strip_suffix('.') {
            Some(trimmed) if !trimmed.is_empty() => trimmed,
            _ => &host,
        };
        let port = u32::from(url.port_or_known_default().unwrap_or(0));
        let bypass = self.no_proxy.iter().any(|entry| {
            if entry.hostname == "*" {
                return entry.port == 0 || entry.port == port;
            }
            if entry.port != 0 && entry.port != port {
                return false;
            }
            (!entry.wildcard && host == entry.hostname)
                || host
                    .strip_suffix(entry.hostname.as_str())
                    .is_some_and(|rest| rest.ends_with('.'))
        });
        (!bypass).then_some(proxy)
    }
}

#[derive(Clone)]
pub struct ReqwestFetch {
    client: reqwest::Client,
    routing: Option<Arc<ProxyRouting>>,
}

struct ProxyRouting {
    tls: Option<Arc<rustls::ClientConfig>>,
    proxy: ProxyConfig,
    follow_redirects: bool,
    idle_timeout: Option<Duration>,
}

pub(crate) fn websocket_http_config(
    options: &crate::types::StreamOptions,
) -> Result<HttpConfig, StreamError> {
    options_http_config(options)
}

fn options_http_config(options: &crate::types::StreamOptions) -> Result<HttpConfig, StreamError> {
    if let Some(config) = &options.http {
        return Ok(config.clone());
    }
    let lookup = |name: &str| {
        options
            .session_env
            .get(name)
            .or_else(|| options.env.get(name))
            .cloned()
    };
    resolve_http_config(
        None,
        None,
        &lookup,
        options
            .extra_ca
            .get(lookup("NODE_EXTRA_CA_CERTS").as_deref(), None),
    )
}

pub fn fetch_for_options(
    options: &crate::types::StreamOptions,
) -> Result<ReqwestFetch, StreamError> {
    pooled_fetch(options, true)
}

pub fn fetch_for_options_without_redirects(
    options: &crate::types::StreamOptions,
) -> Result<ReqwestFetch, StreamError> {
    pooled_fetch(options, false)
}

fn pooled_fetch(
    options: &crate::types::StreamOptions,
    follow_redirects: bool,
) -> Result<ReqwestFetch, StreamError> {
    let config = options_http_config(options)?;
    match &options.session_resources {
        Some(resources) => resources.fetch_for(&config, follow_redirects),
        None => ReqwestFetch::build(follow_redirects, &config),
    }
}

const MAX_REDIRECTS: usize = 10;

impl ReqwestFetch {
    pub fn new() -> Result<Self, StreamError> {
        Self::build(true, &HttpConfig::default())
    }

    pub fn without_redirects() -> Result<Self, StreamError> {
        Self::build(false, &HttpConfig::default())
    }

    pub fn with_config(config: &HttpConfig) -> Result<Self, StreamError> {
        Self::build(true, config)
    }

    pub fn with_config_without_redirects(config: &HttpConfig) -> Result<Self, StreamError> {
        Self::build(false, config)
    }

    pub(crate) fn build(follow_redirects: bool, config: &HttpConfig) -> Result<Self, StreamError> {
        let idle_timeout = match config.idle_timeout_ms {
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(ms)),
            None => Some(BODY_IDLE_TIMEOUT),
        };
        let proxied = !config.proxy.is_empty();
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        if let Some(timeout) = idle_timeout {
            builder = builder.read_timeout(timeout);
        }
        for der in config.extra_ca_der.iter() {
            let certificate = reqwest::Certificate::from_der(der)
                .map_err(|_| StreamError::named("TypeError", "Invalid CA certificate"))?;
            builder = builder.add_root_certificate(certificate);
        }
        if proxied {
            let proxy = config.proxy.clone();
            builder = builder.proxy(reqwest::Proxy::custom(move |url| {
                proxy.proxy_for(url).map(proxy_url_for_reqwest)
            }));
        }
        let client = builder.build().map_err(connection_error)?;
        let routing = Some(Arc::new(ProxyRouting {
            tls: proxied
                .then(|| tunnel_tls_config(&config.extra_ca_der))
                .transpose()?,
            proxy: config.proxy.clone(),
            follow_redirects,
            idle_timeout,
        }));
        Ok(Self { client, routing })
    }

    async fn send_with_reqwest(&self, request: &HttpRequest) -> Result<HttpResponse, StreamError> {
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
            merge_header(&mut headers, name.as_str(), value.as_bytes());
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
    }

    async fn send_once(
        &self,
        routing: Option<&ProxyRouting>,
        request: &HttpRequest,
    ) -> Result<HttpResponse, StreamError> {
        if let Some(routing) = routing
            && let Ok(url) = reqwest::Url::parse(&request.url)
            && url.scheme() == "http"
            && let Some(proxy) = routing.proxy.proxy_for(&url)
        {
            return tunnel_send(request, &url, proxy, routing).await;
        }
        self.send_with_reqwest(request).await
    }
}

fn merge_header(headers: &mut HttpHeaders, name: &str, value: &[u8]) {
    let value = String::from_utf8_lossy(value);
    headers
        .entry(name.to_owned())
        .and_modify(|existing| {
            existing.push_str(", ");
            existing.push_str(&value);
        })
        .or_insert_with(|| value.into_owned());
}

fn proxy_url_for_reqwest(proxy: &reqwest::Url) -> reqwest::Url {
    let mut url = proxy.clone();
    if !url.username().is_empty() && url.password().is_none() {
        let _ = url.set_password(Some(""));
    }
    url
}

pub(crate) fn proxy_basic_authorization(proxy: &reqwest::Url) -> Option<String> {
    proxy_authorization(proxy).and_then(|value| value.to_str().ok().map(str::to_owned))
}

fn proxy_authorization(proxy: &reqwest::Url) -> Option<hyper::http::HeaderValue> {
    use base64::Engine;

    let decode = |text: &str| {
        percent_decode(text.as_bytes())
            .decode_utf8_lossy()
            .into_owned()
    };
    let username = decode(proxy.username());
    if username.is_empty() {
        return None;
    }
    let password = proxy.password().map(decode).unwrap_or_default();
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    hyper::http::HeaderValue::from_str(&format!("Basic {token}")).ok()
}

pub(crate) fn tunnel_tls_config(
    extra_ca_der: &[Vec<u8>],
) -> Result<Arc<rustls::ClientConfig>, StreamError> {
    let invalid = |message: &str| StreamError::named("TypeError", message.to_owned());
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for der in extra_ca_der {
        roots
            .add(rustls::pki_types::CertificateDer::from(der.clone()))
            .map_err(|_| invalid("Invalid CA certificate"))?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| invalid("TLS configuration failed"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

async fn bounded<F: std::future::Future>(
    limit: Option<Duration>,
    future: F,
) -> Result<F::Output, StreamError> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, future)
            .await
            .map_err(|_| StreamError::named("APIConnectionTimeoutError", "Request timed out.")),
        None => Ok(future.await),
    }
}

async fn tunnel_send(
    request: &HttpRequest,
    url: &reqwest::Url,
    proxy: &reqwest::Url,
    routing: &ProxyRouting,
) -> Result<HttpResponse, StreamError> {
    let idle_timeout = routing.idle_timeout;
    use hyper::http::{HeaderName, HeaderValue, Method, Request, Uri};
    use hyper_util::client::legacy::connect::{HttpConnector, proxy::Tunnel};
    use tower_service::Service;

    let failure = |message: String| StreamError::named("APIConnectionError", message);
    let host = url
        .host_str()
        .ok_or_else(|| StreamError::named("TypeError", "Invalid URL"))?;
    let port = url.port_or_known_default().unwrap_or(80);
    let proxy_uri: Uri = proxy
        .as_str()
        .parse()
        .map_err(|_| StreamError::named("TypeError", "Invalid proxy URL"))?;
    let target: Uri = format!("http://{host}:{port}")
        .parse()
        .map_err(|_| StreamError::named("TypeError", "Invalid URL"))?;
    let mut connector = HttpConnector::new();
    connector.enforce_http(false);
    let tls = routing
        .tls
        .clone()
        .ok_or_else(|| StreamError::named("TypeError", "Invalid proxy configuration"))?;
    let secure = hyper_rustls::HttpsConnector::from((connector, tls));
    let mut tunnel = Tunnel::new(proxy_uri, secure);
    if let Some(auth) = proxy_authorization(proxy) {
        tunnel = tunnel.with_auth(auth);
    }
    let stream = bounded(idle_timeout, tunnel.call(target))
        .await?
        .map_err(|error| failure(format!("Connection error.: {error}")))?;
    let (mut sender, connection) = bounded(
        idle_timeout,
        hyper::client::conn::http1::handshake::<_, http_body_util::Full<Bytes>>(stream),
    )
    .await?
    .map_err(|error| failure(format!("Connection error.: {error}")))?;
    tokio::spawn(connection);

    let method = Method::from_bytes(request.method.as_bytes())
        .map_err(|error| StreamError::new(error.to_string()))?;
    let body = request
        .body_bytes
        .clone()
        .unwrap_or_else(|| Bytes::from(request.body.to_string()));
    let origin_form = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let mut builder = Request::builder().method(method).uri(origin_form);
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let mut has_host = false;
    for (name, value) in &request.headers {
        let header = HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| StreamError::new(error.to_string()))?;
        has_host |= header == hyper::http::header::HOST;
        let value =
            HeaderValue::from_str(value).map_err(|error| StreamError::new(error.to_string()))?;
        builder = builder.header(header, value);
    }
    if !has_host {
        builder = builder.header(hyper::http::header::HOST, authority);
    }
    if !request
        .headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("accept-encoding"))
    {
        builder = builder.header(hyper::http::header::ACCEPT_ENCODING, "gzip, zstd");
    }
    let outgoing = builder
        .body(http_body_util::Full::new(body))
        .map_err(|error| StreamError::new(error.to_string()))?;
    let response = bounded(idle_timeout, sender.send_request(outgoing))
        .await?
        .map_err(|error| failure(format!("Connection error.: {error}")))?;
    let status = response.status().as_u16();
    let mut headers = HttpHeaders::new();
    for (name, value) in response.headers() {
        merge_header(&mut headers, name.as_str(), value.as_bytes());
    }
    let encoding = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, value)| value.trim().to_ascii_lowercase())
        .filter(|value| matches!(value.as_str(), "gzip" | "x-gzip" | "zstd"));
    if encoding.is_some() {
        headers.retain(|name, _| {
            !name.eq_ignore_ascii_case("content-encoding")
                && !name.eq_ignore_ascii_case("content-length")
        });
    }
    let body = (!matches!(status, 204 | 205 | 304)).then(|| {
        let incoming = response.into_body();
        let stream = futures::stream::unfold(
            (incoming, false),
            move |(mut incoming, finished)| async move {
                use http_body_util::BodyExt;

                if finished {
                    return None;
                }
                loop {
                    let next = match idle_timeout {
                        Some(limit) => match tokio::time::timeout(limit, incoming.frame()).await {
                            Ok(frame) => frame,
                            Err(_) => {
                                return Some((
                                    Err(StreamError::named(
                                        "APIConnectionTimeoutError",
                                        "Request timed out.",
                                    )),
                                    (incoming, true),
                                ));
                            }
                        },
                        None => incoming.frame().await,
                    };
                    match next {
                        None => return None,
                        Some(Err(error)) => {
                            return Some((
                                Err(StreamError::named(
                                    "APIConnectionError",
                                    format!("Connection error.: {error}"),
                                )),
                                (incoming, true),
                            ));
                        }
                        Some(Ok(frame)) => {
                            if let Ok(data) = frame.into_data()
                                && !data.is_empty()
                            {
                                return Some((Ok(data), (incoming, false)));
                            }
                        }
                    }
                }
            },
        );
        decode_body(encoding.as_deref(), Box::pin(stream))
    });
    Ok(HttpResponse {
        info: HttpResponseInfo { status, headers },
        body,
    })
}

fn decode_body(encoding: Option<&str>, stream: HttpBody) -> HttpBody {
    use async_compression::tokio::bufread::{GzipDecoder, ZstdDecoder};
    use tokio_util::io::{ReaderStream, StreamReader};

    let Some(encoding) = encoding else {
        return stream;
    };
    let reader = StreamReader::new(
        stream.map(|chunk| chunk.map_err(|error| std::io::Error::other(error.message))),
    );
    let failure = |error: std::io::Error| {
        StreamError::named("APIConnectionError", format!("Connection error.: {error}"))
    };
    if encoding == "zstd" {
        Box::pin(
            ReaderStream::new(ZstdDecoder::new(reader)).map(move |chunk| chunk.map_err(failure)),
        )
    } else {
        Box::pin(
            ReaderStream::new(GzipDecoder::new(reader)).map(move |chunk| chunk.map_err(failure)),
        )
    }
}

pub fn redirect_target(
    current: &reqwest::Url,
    response: &HttpResponse,
) -> Option<(u16, reqwest::Url)> {
    let status = response.info.status;
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = response
        .info
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("location"))?
        .1;
    let next = current.join(location).ok()?;
    matches!(next.scheme(), "http" | "https").then_some((status, next))
}

#[derive(Clone, Copy)]
pub enum CrossOriginHeaders<'a> {
    KeepOnly(&'a [&'a str]),
    DropMatching(&'a [&'a str]),
}

pub const CREDENTIAL_HEADER_MARKERS: [&str; 7] = [
    "auth",
    "key",
    "token",
    "secret",
    "cookie",
    "credential",
    "password",
];

pub fn redirected_request(
    request: &HttpRequest,
    status: u16,
    from: &reqwest::Url,
    to: &reqwest::Url,
    cross_origin: CrossOriginHeaders<'_>,
) -> HttpRequest {
    let mut next = request.clone();
    next.url = to.to_string();
    let drop_body = match status {
        303 => !matches!(request.method.as_str(), "GET" | "HEAD"),
        301 | 302 => request.method == "POST",
        _ => false,
    };
    if drop_body {
        if request.method != "HEAD" {
            next.method = "GET".into();
        }
        next.body = Value::Null;
        next.body_bytes = Some(Bytes::new());
        next.headers.retain(|name, _| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "content-length" | "content-type" | "content-encoding" | "transfer-encoding"
            )
        });
    }
    if from.origin() != to.origin() {
        next.headers.retain(|name, _| {
            let name = name.to_ascii_lowercase();
            match cross_origin {
                CrossOriginHeaders::KeepOnly(allowed) => allowed.contains(&name.as_str()),
                CrossOriginHeaders::DropMatching(markers) => {
                    name != "host" && !markers.iter().any(|marker| name.contains(marker))
                }
            }
        });
    }
    next
}

impl Fetch for ReqwestFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            let Some(routing) = self.routing.as_deref() else {
                return self.send_once(None, request).await;
            };
            let mut current = request.clone();
            for _ in 0..=MAX_REDIRECTS {
                let response = self.send_once(Some(routing), &current).await?;
                let Ok(from) = reqwest::Url::parse(&current.url) else {
                    return Ok(response);
                };
                let target = routing
                    .follow_redirects
                    .then(|| redirect_target(&from, &response))
                    .flatten();
                let Some((status, to)) = target else {
                    return Ok(response);
                };
                current = redirected_request(
                    &current,
                    status,
                    &from,
                    &to,
                    CrossOriginHeaders::DropMatching(&CREDENTIAL_HEADER_MARKERS),
                );
            }
            Err(StreamError::named(
                "APIConnectionError",
                "Connection error.: too many redirects",
            ))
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
