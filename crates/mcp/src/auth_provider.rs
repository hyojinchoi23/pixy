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

pub struct FailingMcpFetch(pub String);

impl McpFetch for FailingMcpFetch {
    fn fetch(
        &self,
        _request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>> {
        let message = self.0.clone();
        Box::pin(async move { Err(McpFailure::Network(message)) })
    }
}

pub struct ReqwestMcpFetch {
    fetch: pixy_ai::utils::http::ReqwestFetch,
}

impl ReqwestMcpFetch {
    pub fn with_config(config: &pixy_ai::utils::http::HttpConfig) -> Result<Self, McpFailure> {
        pixy_ai::utils::http::ReqwestFetch::with_config(config)
            .map(|fetch| Self { fetch })
            .map_err(|error| McpFailure::Network(error.message))
    }
}

impl McpFetch for ReqwestMcpFetch {
    fn fetch(
        &self,
        request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>> {
        let fetch = self.fetch.clone();
        Box::pin(async move {
            use futures::StreamExt;
            use pixy_ai::utils::http::{Fetch, HttpRequest};

            let outgoing = HttpRequest {
                method: request.method.clone(),
                url: request.url.to_string(),
                headers: request.headers.clone().into_iter().collect(),
                body: serde_json::Value::Null,
                body_bytes: Some(bytes::Bytes::from(request.body.clone().unwrap_or_default())),
            };
            let signal = request.signal.clone();
            let send = fetch.fetch(&outgoing);
            let response = match &signal {
                Some(signal) => tokio::select! {
                    () = signal.cancelled() => return Err(McpFailure::Abort(
                        signal.reason().unwrap_or_else(|| crate::abort::DEFAULT_ABORT_REASON.into()),
                    )),
                    response = send => response,
                },
                None => send.await,
            }
            .map_err(|error| McpFailure::Network(error.message))?;
            let headers: IndexMap<String, String> = response
                .info
                .headers
                .into_iter()
                .map(|(name, value)| (name.to_lowercase(), value))
                .collect();
            let body: Option<McpBodyStream> = response.body.map(|stream| {
                let stream =
                    stream.map(|chunk| chunk.map_err(|error| McpFailure::Network(error.message)));
                match signal {
                    Some(signal) => {
                        Box::pin(stream.take_until(signal.cancelled())) as McpBodyStream
                    }
                    None => Box::pin(stream) as McpBodyStream,
                }
            });
            Ok(McpHttpResponse {
                status: response.info.status,
                headers,
                body,
            })
        })
    }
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
