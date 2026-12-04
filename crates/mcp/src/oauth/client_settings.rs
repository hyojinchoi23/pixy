//! The OAuth client that sign-in and refreshes use for one MCP server: its settings, how it identifies
//! itself (a pre-registered client, a Client ID Metadata Document, or dynamic client registration), and
//! the `McpOAuthProvider` built from them.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures::Stream;
use futures::future::BoxFuture;
use sha2::{Digest, Sha256};
use tokio::time::Sleep;
use url::Url;

use crate::auth_provider::{McpBodyStream, McpFetch, McpHttpRequest, McpHttpResponse, SharedFetch};
use crate::oauth::discovery::{default_fetch, parse_url};
use crate::oauth::flow::{OAuthClientMetadataDocument, OAuthFlowResult};
use crate::oauth::provider::{
    McpOAuthProvider, McpOAuthProviderOptions, McpOAuthStateStore, RedirectHandler,
};
use crate::oauth::types::{
    AuthorizationServerMetadata, OAuthClientInformation, OAuthClientMetadata,
};
use crate::protocol::jsonrpc::McpFailure;

/// Client settings of one MCP server, usually from the application's configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpOAuthSettings {
    /// Pre-registered client id. Without it, sign-in uses a Client ID Metadata Document or registers a client.
    pub client_id: Option<String>,
    /// Already resolved.
    pub client_secret: Option<String>,
    /// Port of the loopback callback server, for clients registered with a fixed redirect URI. Without
    /// `callback_url`, the redirect URI is `http://127.0.0.1:<port>/callback`. Only `listen_for_loopback_sign_in`
    /// and the redirect URI of refreshes use it; `start_mcp_sign_in` and `complete_mcp_sign_in` take theirs from
    /// the caller.
    pub callback_port: Option<u16>,
    /// Loopback redirect URI registered for `client_id`, for example `http://localhost:8080/oauth/callback`.
    /// Without a port, the callback server listens on `callback_port` or a free port, which is added to the
    /// URI (RFC 8252). Default: `http://127.0.0.1/callback`. Like `callback_port`, only `listen_for_loopback_sign_in`
    /// and refreshes use it.
    pub callback_url: Option<String>,
    /// Scopes to request, separated by spaces. Default: the scopes the server advertises.
    pub scope: Option<String>,
    /// `client_name` for dynamic client registration. Default: the application's `client_name`.
    pub client_name: Option<String>,
    /// How to identify without `client_id`. `Auto` (default): a Client ID Metadata Document when the
    /// authorization server supports them for public clients and the documents list the redirect URI,
    /// otherwise dynamic client registration; with `client_name`, always dynamic client registration.
    /// `Cimd`: always the document, and sign-in fails without support. `Dcr`: always dynamic client
    /// registration.
    pub client_registration: Option<ClientRegistration>,
    /// Authorization server metadata document to use instead of discovery through the server, for servers
    /// that advertise a wrong authorization server or none. It is trusted as configured.
    pub auth_server_metadata_url: Option<Url>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientRegistration {
    Auto,
    Dcr,
    Cimd,
}

/// The Client ID Metadata Documents an application publishes: `<base_url>/client.json`, and for each MCP
/// server `<base_url>/<callback ID>/client.json`, whose redirect URIs carry the path `<path>/<callback ID>`.
pub trait McpClientMetadataDocuments: Send + Sync {
    fn base_url(&self) -> String;

    /// Whether the documents list `redirect_url`. Loopback redirect URIs match on any port (RFC 8252).
    fn lists_redirect_url(&self, redirect_url: &str) -> bool;
}

/// State store of one MCP server, with a lock that keeps other processes from refreshing at the same time.
pub trait McpOAuthServerStore: McpOAuthStateStore {
    /// Run `task` while no other process refreshes the server's tokens. Not reentrant: `start_mcp_sign_in` and
    /// `create_mcp_auth_provider` take it themselves, so never call them from `task`. Fail with
    /// `McpRefreshLockBusyError` when another process holds the lock for the whole wait: `start_mcp_sign_in`
    /// then goes to the browser step. Any other error fails the sign-in or refresh. Tasks that have nothing
    /// to report answer `Authorized`.
    fn with_refresh_lock<'a>(
        &'a self,
        task: BoxFuture<'a, Result<OAuthFlowResult, McpFailure>>,
    ) -> BoxFuture<'a, Result<OAuthFlowResult, McpFailure>>;
}

/// The OAuth client of one MCP server: where its state lives, its settings, and the application's identity.
#[derive(Clone)]
pub struct McpOAuthClientOptions {
    pub server_url: String,
    pub store: Arc<dyn McpOAuthServerStore>,
    pub settings: McpOAuthSettings,
    /// `client_name` for dynamic client registration unless `settings.client_name` names another: the application.
    pub client_name: String,
    pub client_uri: Option<String>,
    /// Omitted: dynamic client registration only.
    pub client_metadata_documents: Option<Arc<dyn McpClientMetadataDocuments>>,
    /// How requests reach the network. Default: a new reqwest client.
    pub fetch: Option<SharedFetch>,
}

pub fn ignore_redirect() -> RedirectHandler {
    Arc::new(|_url| Box::pin(async { Ok(()) }))
}

/// An `McpOAuthProvider` for the client, redirecting to `redirect_url` or the document's variant of it.
pub fn create_oauth_client_provider(
    options: &McpOAuthClientOptions,
    redirect_url: &str,
    on_redirect: RedirectHandler,
) -> Result<McpOAuthProvider, McpFailure> {
    let settings = &options.settings;
    let documents = options.client_metadata_documents.clone();
    let client_metadata_document = offers_client_metadata_document(
        settings,
        documents.as_deref(),
        redirect_url,
    )
    .then(|| {
        let server_url = options.server_url.clone();
        let redirect_url = redirect_url.to_owned();
        let registration = settings.client_registration;
        let documents = documents.clone();
        let closure: crate::oauth::provider::ClientMetadataDocumentFn =
            Arc::new(move |metadata: Option<&AuthorizationServerMetadata>| {
                let Some(documents) = documents
                    .as_ref()
                    .filter(|documents| documents.lists_redirect_url(&redirect_url))
                else {
                    return Err(McpFailure::other(format!(
                        "oauth.clientRegistration \"cimd\" needs Client ID Metadata Documents that list the redirect URI {redirect_url}"
                    )));
                };
                let document = client_metadata_document(
                    &server_url,
                    &redirect_url,
                    metadata,
                    &documents.base_url(),
                )?;
                if document.is_none() && registration == Some(ClientRegistration::Cimd) {
                    return Err(McpFailure::other(
                        "The authorization server does not support Client ID Metadata Documents for public clients; remove oauth.clientRegistration \"cimd\"",
                    ));
                }
                Ok(document)
            });
        closure
    });
    McpOAuthProvider::new(McpOAuthProviderOptions {
        server_url: options.server_url.clone(),
        redirect_url: redirect_url.to_owned(),
        client_metadata: OAuthClientMetadata {
            client_name: Some(
                settings
                    .client_name
                    .clone()
                    .unwrap_or_else(|| options.client_name.clone()),
            ),
            extra: options
                .client_uri
                .iter()
                .map(|uri| {
                    (
                        "client_uri".to_owned(),
                        serde_json::Value::String(uri.clone()),
                    )
                })
                .collect(),
            ..OAuthClientMetadata::default()
        },
        client_metadata_document,
        client_id: settings.client_id.clone(),
        client_secret: settings.client_secret.clone(),
        store: Some(options.store.clone()),
        on_redirect,
    })
}

/// Whether the client may identify with a Client ID Metadata Document instead of registering. `Auto`
/// registers when the user asked for a client name or the documents do not list the redirect URI.
pub fn offers_client_metadata_document(
    settings: &McpOAuthSettings,
    documents: Option<&dyn McpClientMetadataDocuments>,
    redirect_url: &str,
) -> bool {
    let registration = settings
        .client_registration
        .unwrap_or(ClientRegistration::Auto);
    if registration != ClientRegistration::Auto {
        return registration == ClientRegistration::Cimd;
    }
    settings.client_id.as_deref().is_none_or(str::is_empty)
        && settings.client_name.as_deref().is_none_or(str::is_empty)
        && documents.is_some_and(|documents| documents.lists_redirect_url(redirect_url))
}

/// The Client ID Metadata Document to use, chosen like Codex chooses its own, or `None` when the
/// authorization server does not support documents for public clients. Without the `iss` parameter in
/// authorization responses (RFC 9207), the redirect URI and the document are specific to the MCP server,
/// so a response cannot be mixed up with one from another authorization server (RFC 9700 section 4.4.2.2).
fn client_metadata_document(
    server_url: &str,
    redirect_url: &str,
    metadata: Option<&AuthorizationServerMetadata>,
    base_url: &str,
) -> Result<Option<OAuthClientMetadataDocument>, McpFailure> {
    let Some(metadata) = metadata.filter(|metadata| {
        metadata.client_id_metadata_document_supported == Some(true)
            && metadata
                .token_endpoint_auth_methods_supported
                .as_ref()
                .is_some_and(|methods| methods.iter().any(|method| method == "none"))
    }) else {
        return Ok(None);
    };
    if metadata.authorization_response_iss_parameter_supported == Some(true) {
        return Ok(Some(OAuthClientMetadataDocument {
            url: format!("{base_url}/client.json"),
            redirect_url: redirect_url.to_owned(),
        }));
    }
    let mut redirect = parse_url(redirect_url)?;
    let path = server_specific_path(redirect.path(), server_url)?;
    redirect.set_path(&path);
    Ok(Some(OAuthClientMetadataDocument {
        url: format!("{base_url}/{}/client.json", callback_id(server_url)?),
        redirect_url: redirect.to_string(),
    }))
}

/// The path of the redirect URI of a server-specific Client ID Metadata Document: `<path>/<callback ID>`.
pub fn server_specific_path(path: &str, server_url: &str) -> Result<String, McpFailure> {
    Ok(format!(
        "{}/{}",
        path.strip_suffix('/').unwrap_or(path),
        callback_id(server_url)?
    ))
}

/// 12 characters identifying an MCP server URL in callback paths, computed like Codex does.
fn callback_id(server_url: &str) -> Result<String, McpFailure> {
    let mut url = parse_url(server_url)?;
    url.set_fragment(None);
    Ok(URL_SAFE_NO_PAD.encode(&Sha256::digest(url.as_str().as_bytes())[..9]))
}

/// Redirect URIs a stored client was registered with.
pub fn registered_redirect_urls(client: Option<&OAuthClientInformation>) -> Vec<String> {
    client
        .and_then(|client| client.metadata.as_ref())
        .map(|metadata| metadata.redirect_uris.clone())
        .unwrap_or_default()
}

/// Bounds each request to the authorization server, so an unresponsive one cannot hold the refresh lock,
/// delay shutdown, or keep a sign-in waiting for long.
pub const OAUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

const TIMEOUT_REASON: &str = "The operation was aborted due to timeout";

struct TimedFetch {
    inner: SharedFetch,
    timeout: Duration,
}

struct TimedBody {
    inner: McpBodyStream,
    deadline: Pin<Box<Sleep>>,
    expired: bool,
}

impl Stream for TimedBody {
    type Item = Result<bytes::Bytes, McpFailure>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.expired {
            return Poll::Ready(None);
        }
        if self.deadline.as_mut().poll(context).is_ready() {
            self.expired = true;
            return Poll::Ready(Some(Err(McpFailure::Abort(TIMEOUT_REASON.into()))));
        }
        self.inner.as_mut().poll_next(context)
    }
}

impl McpFetch for TimedFetch {
    fn fetch(
        &self,
        request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>> {
        let inner = self.inner.clone();
        let deadline = Box::pin(tokio::time::sleep(self.timeout));
        Box::pin(async move {
            let mut deadline = deadline;
            let response = tokio::select! {
                response = crate::oauth::discovery::send(&inner, request) => response?,
                () = &mut deadline => return Err(McpFailure::Abort(TIMEOUT_REASON.into())),
            };
            let McpHttpResponse {
                status,
                headers,
                body,
            } = response;
            let body = body.map(|inner| -> McpBodyStream {
                Box::pin(TimedBody {
                    inner,
                    deadline,
                    expired: false,
                })
            });
            Ok(McpHttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

/// `fetch` with `OAUTH_REQUEST_TIMEOUT` per request, on top of the request's own signal.
pub fn timed_fetch(fetch: Option<SharedFetch>) -> Result<SharedFetch, McpFailure> {
    timed_fetch_with(fetch, OAUTH_REQUEST_TIMEOUT)
}

pub fn timed_fetch_with(
    fetch: Option<SharedFetch>,
    timeout: Duration,
) -> Result<SharedFetch, McpFailure> {
    let inner = match fetch {
        Some(fetch) => fetch,
        None => default_fetch()?,
    };
    Ok(Arc::new(TimedFetch { inner, timeout }))
}

const CALLBACK_HOST: &str = "127.0.0.1";
const CALLBACK_PATH: &str = "/callback";

/// Redirect URI when the settings name none and no client is stored.
pub const DEFAULT_REDIRECT_URL: &str = "http://127.0.0.1/callback";

/// Where the loopback callback server listens and the redirect URI it serves, from `callback_url` and `callback_port`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopbackSettings {
    /// The redirect URI, without the port unless one is configured.
    pub url: String,
    /// Address to listen on.
    pub host: String,
    /// Host name in the redirect URI.
    pub redirect_host: String,
    pub port: Option<u16>,
    pub path: String,
    /// The exact redirect URI, when the port is fixed.
    pub fixed_redirect_url: Option<String>,
}

/// The loopback callback settings of `settings`.
pub fn loopback_settings(settings: &McpOAuthSettings) -> Result<LoopbackSettings, McpFailure> {
    let configured = settings
        .callback_url
        .clone()
        .unwrap_or_else(|| format!("http://{CALLBACK_HOST}{CALLBACK_PATH}"));
    let mut url = parse_url(&configured)?;
    let address = url
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = url.port().or(settings.callback_port);
    let mut fixed_redirect_url = None;
    if url.port().is_some() {
        fixed_redirect_url.clone_from(&settings.callback_url);
    } else if let Some(port) = port {
        let _ = url.set_port(Some(port));
        fixed_redirect_url = Some(url.to_string());
    }
    Ok(LoopbackSettings {
        url: configured,
        host: if address == "localhost" {
            CALLBACK_HOST.to_owned()
        } else {
            address.clone()
        },
        redirect_host: address,
        port,
        path: url.path().to_owned(),
        fixed_redirect_url,
    })
}
