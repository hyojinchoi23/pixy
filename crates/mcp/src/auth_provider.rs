use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use futures::Stream;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use url::Url;

use crate::abort::AbortSignal;
use crate::protocol::jsonrpc::McpFailure;

pub type McpBodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, McpFailure>> + Send>>;

/// A request an MCP HTTP transport sends. Header names are lowercase.
#[derive(Clone, Debug)]
pub struct McpHttpRequest {
    pub method: String,
    pub url: Url,
    pub headers: IndexMap<String, String>,
    pub body: Option<String>,
    pub signal: Option<AbortSignal>,
}

/// A response to an {@link McpHttpRequest}. Header names are lowercase; repeated headers are joined with `, `.
pub struct McpHttpResponse {
    pub status: u16,
    pub headers: IndexMap<String, String>,
    pub body: Option<McpBodyStream>,
}

impl McpHttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_lowercase()).map(String::as_str)
    }

    pub fn discard(&mut self) {
        self.body = None;
    }
}

/// How an MCP HTTP transport reaches the network; shared by everything that makes requests for it.
pub trait McpFetch: Send + Sync {
    fn fetch(
        &self,
        request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>>;
}

pub struct ReqwestMcpFetch {
    client: reqwest::Client,
}

impl ReqwestMcpFetch {
    pub fn new() -> Result<Self, McpFailure> {
        reqwest::Client::builder()
            .use_rustls_tls()
            .build()
            .map(|client| Self { client })
            .map_err(|error| McpFailure::Network(error.to_string()))
    }
}

impl McpFetch for ReqwestMcpFetch {
    fn fetch(
        &self,
        request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>> {
        let client = self.client.clone();
        Box::pin(async move {
            use futures::StreamExt;
            let method = reqwest::Method::from_bytes(request.method.as_bytes())
                .map_err(|error| McpFailure::Network(error.to_string()))?;
            let mut builder = client.request(method, request.url.clone());
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            if let Some(body) = request.body.clone() {
                builder = builder.body(body);
            }
            let signal = request.signal.clone();
            let send = builder.send();
            let response = match &signal {
                Some(signal) => tokio::select! {
                    () = signal.cancelled() => return Err(McpFailure::Abort(
                        signal.reason().unwrap_or_else(|| crate::abort::DEFAULT_ABORT_REASON.into()),
                    )),
                    response = send => response,
                },
                None => send.await,
            }
            .map_err(|error| McpFailure::Network(describe_network_error(&error)))?;
            let status = response.status().as_u16();
            let mut headers: IndexMap<String, String> = IndexMap::new();
            for (name, value) in response.headers() {
                let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                headers
                    .entry(name.as_str().to_owned())
                    .and_modify(|existing| {
                        existing.push_str(", ");
                        existing.push_str(&value);
                    })
                    .or_insert(value);
            }
            let stream = response.bytes_stream().map(|chunk| {
                chunk.map_err(|error| McpFailure::Network(describe_network_error(&error)))
            });
            let body: McpBodyStream = match signal {
                Some(signal) => Box::pin(stream.take_until(signal.cancelled())),
                None => Box::pin(stream),
            };
            Ok(McpHttpResponse {
                status,
                headers,
                body: Some(body),
            })
        })
    }
}

fn describe_network_error(error: &reqwest::Error) -> String {
    use std::error::Error;
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        message.push_str(": ");
        message.push_str(&next.to_string());
        source = next.source();
    }
    message
}

pub type SharedFetch = Arc<dyn McpFetch>;

/// What the authorization provider is told about a rejected request.
pub struct UnauthorizedContext {
    pub status: u16,
    pub www_authenticate: Option<String>,
    pub server_url: Url,
    pub fetch: SharedFetch,
    /// Access token the rejected request carried, if any. A different current token means another request already refreshed it.
    pub token: Option<String>,
}

/// Supplies bearer tokens to an MCP HTTP transport and may refresh them after a 401 response.
pub trait AuthProvider: Send + Sync {
    /// Token for the next request. May refresh it over the network first, so the transport calls it only
    /// before requests whose answer it waits for. Closing a session reuses the token of the last request.
    fn token(&self) -> BoxFuture<'_, Option<String>>;

    fn on_unauthorized(
        &self,
        _context: UnauthorizedContext,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async { Ok(()) })
    }

    fn handles_unauthorized(&self) -> bool {
        false
    }
}
