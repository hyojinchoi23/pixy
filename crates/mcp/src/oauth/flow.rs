//! Adapted from modelcontextprotocol/typescript-sdk v1.29.0 src/client/auth.ts.
//! Copyright (c) 2024 Anthropic, PBC. Licensed under MIT; see THIRD_PARTY_NOTICES/.
//! Modified to remove SDK/Zod dependencies and use WebCrypto for PKCE.

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use indexmap::IndexMap;
use rand::RngCore;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::abort::AbortSignal;
use crate::auth_provider::{AuthProvider, McpHttpRequest, SharedFetch, UnauthorizedContext};
use crate::oauth::discovery::{
    AuthorizationServerDiscoveryOptions, OAuthServerInfoOptions, default_fetch,
    discover_authorization_server_metadata, discover_oauth_server_info, parse_url,
    parse_www_authenticate, read_json, read_text, select_resource, send,
};
use crate::oauth::errors::OAuthFailure;
use crate::oauth::types::{
    AuthorizationServerMetadata, OAuthClientInformation, OAuthClientMetadata, OAuthDiscoveryState,
    OAuthServerInfo, OAuthTokens, is_http_url, parse_client_information, parse_oauth_tokens,
};
use crate::protocol::jsonrpc::McpFailure;

/// An ordered list of form fields, serialized as `application/x-www-form-urlencoded`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormParams(Vec<(String, String)>);

impl FormParams {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        if let Some(position) = self.0.iter().position(|(key, _)| key == name) {
            self.0[position].1 = value;
            let mut index = 0;
            self.0.retain(|(key, _)| {
                index += 1;
                index - 1 <= position || key != name
            });
        } else {
            self.0.push((name.to_owned(), value));
        }
    }

    pub fn parse(body: &str) -> Self {
        Self(
            url::form_urlencoded::parse(body.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect(),
        )
    }

    pub fn encode(&self) -> String {
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                self.0
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
            )
            .finish()
    }
}

/// A Client ID Metadata Document: an https URL used as `client_id`, and a redirect URI it lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthClientMetadataDocument {
    pub url: String,
    pub redirect_url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidateKind {
    All,
    Client,
    Tokens,
    Verifier,
    Discovery,
}

type Void<'a> = BoxFuture<'a, Result<(), McpFailure>>;

pub trait OAuthClientProvider: Send + Sync {
    fn redirect_url(&self) -> String;

    fn client_metadata(&self) -> OAuthClientMetadata;

    /// Client ID Metadata Document to identify as instead of registering dynamically, or `None` to
    /// register. Called when no client information is stored; the document is not stored. `metadata` is
    /// `None` when the authorization server has none; check `client_id_metadata_document_supported`.
    fn client_metadata_document(
        &self,
        _metadata: Option<&AuthorizationServerMetadata>,
    ) -> Result<Option<OAuthClientMetadataDocument>, McpFailure> {
        Ok(None)
    }

    fn state(&self) -> BoxFuture<'_, Result<Option<String>, McpFailure>> {
        Box::pin(async { Ok(None) })
    }

    fn client_information(
        &self,
    ) -> BoxFuture<'_, Result<Option<OAuthClientInformation>, McpFailure>>;

    /// Whether `save_client_information` keeps what it is given; without it no client can be registered.
    fn persists_client_information(&self) -> bool {
        true
    }

    fn save_client_information(&self, _information: OAuthClientInformation) -> Void<'_> {
        Box::pin(async { Ok(()) })
    }

    fn tokens(&self) -> BoxFuture<'_, Result<Option<OAuthTokens>, McpFailure>>;

    fn save_tokens(&self, tokens: OAuthTokens) -> Void<'_>;

    fn redirect_to_authorization(&self, url: Url) -> Void<'_>;

    fn save_code_verifier(&self, verifier: String) -> Void<'_>;

    fn code_verifier(&self) -> BoxFuture<'_, Result<String, McpFailure>>;

    /// Authenticates a token request in place of the default client authentication; `None` keeps the default.
    fn add_client_authentication<'a>(
        &'a self,
        _headers: &'a mut IndexMap<String, String>,
        _params: &'a mut FormParams,
        _url: &'a Url,
        _metadata: Option<&'a AuthorizationServerMetadata>,
    ) -> Option<Void<'a>> {
        None
    }

    fn invalidate_credentials(&self, _kind: InvalidateKind) -> Void<'_> {
        Box::pin(async { Ok(()) })
    }

    fn save_discovery_state(&self, _state: OAuthDiscoveryState) -> Void<'_> {
        Box::pin(async { Ok(()) })
    }

    fn discovery_state(&self) -> BoxFuture<'_, Result<Option<OAuthDiscoveryState>, McpFailure>> {
        Box::pin(async { Ok(None) })
    }
}

#[derive(Clone, Default)]
pub struct OAuthFlowOptions {
    pub server_url: String,
    pub authorization_code: Option<String>,
    /// `iss` parameter of the authorization response that delivered `authorization_code` (RFC 9207).
    pub iss: Option<String>,
    pub scope: Option<String>,
    pub resource_metadata_url: Option<Url>,
    /// Authorization server metadata document to use instead of discovery, for servers that advertise a
    /// wrong authorization server or none. It is trusted as configured. Must use https, except on loopback.
    pub authorization_server_metadata_url: Option<Url>,
    /// Default: a new reqwest client.
    pub fetch: Option<SharedFetch>,
    /// Aborts every request of the flow. Requests have no time limit of their own; combine with a timeout as needed.
    pub signal: Option<AbortSignal>,
    pub skip_issuer_validation: bool,
    /// Go straight to the authorization redirect instead of refreshing stored tokens, for example when the
    /// server asks for scopes the current grant lacks (a refresh keeps the old scope).
    pub skip_refresh: bool,
    /// Only refresh the stored tokens: return `Redirect` instead of registering a client or preparing an
    /// authorization request, so a pending authorization (its `state` and PKCE verifier) stays usable.
    pub refresh_only: bool,
    /// With `authorization_code`: the redirect URI the authorization request used. The exchange fails before
    /// sending the code when the flow would send another one (RFC 6749 section 4.1.3 requires the same).
    pub authorization_redirect_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OAuthFlowResult {
    Authorized,
    Redirect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientAuthMethod {
    ClientSecretBasic,
    ClientSecretPost,
    None,
}

pub struct TokenRequestOptions<'a> {
    pub metadata: Option<&'a AuthorizationServerMetadata>,
    pub client_information: &'a OAuthClientInformation,
    pub resource: Option<String>,
    pub provider: Option<&'a dyn OAuthClientProvider>,
    pub fetch: &'a SharedFetch,
    pub signal: Option<AbortSignal>,
}

fn is_loopback(hostname: &str) -> bool {
    matches!(hostname, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// The OpenID Connect `application_type` for `redirect_uris` (MCP SEP-837). Without one, OpenID Connect servers
/// assume `web`, which rejects http loopback redirect URIs. Loopback hosts and custom schemes are native (RFC 8252).
fn application_type(redirect_uris: &[String]) -> &'static str {
    let native = redirect_uris.iter().any(|uri| {
        Url::parse(uri)
            .is_ok_and(|url| !is_http_url(&url) || url.host_str().is_some_and(is_loopback))
    });
    if native { "native" } else { "web" }
}

fn secure_endpoint(value: &str) -> Result<Url, McpFailure> {
    let url = parse_url(value)?;
    if url.scheme() != "https" && !url.host_str().is_some_and(is_loopback) {
        return Err(OAuthFailure::InsecureEndpoint {
            endpoint: url.to_string(),
        }
        .into());
    }
    Ok(url)
}

fn select_client_auth_method(
    information: &OAuthClientInformation,
    supported: &[String],
) -> ClientAuthMethod {
    let hinted = information
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.token_endpoint_auth_method.as_deref());
    if let Some(hinted) = hinted
        && ["client_secret_basic", "client_secret_post", "none"].contains(&hinted)
        && (supported.is_empty() || supported.iter().any(|method| method == hinted))
    {
        return match hinted {
            "client_secret_basic" => ClientAuthMethod::ClientSecretBasic,
            "client_secret_post" => ClientAuthMethod::ClientSecretPost,
            _ => ClientAuthMethod::None,
        };
    }
    let has_secret = information
        .client_secret
        .as_deref()
        .is_some_and(|secret| !secret.is_empty());
    let supports = |method: &str| supported.iter().any(|item| item == method);
    if supported.is_empty() {
        return if has_secret {
            ClientAuthMethod::ClientSecretBasic
        } else {
            ClientAuthMethod::None
        };
    }
    if has_secret && supports("client_secret_basic") {
        return ClientAuthMethod::ClientSecretBasic;
    }
    if has_secret && supports("client_secret_post") {
        return ClientAuthMethod::ClientSecretPost;
    }
    if supports("none") {
        return ClientAuthMethod::None;
    }
    if has_secret {
        ClientAuthMethod::ClientSecretPost
    } else {
        ClientAuthMethod::None
    }
}

fn apply_client_authentication(
    method: ClientAuthMethod,
    information: &OAuthClientInformation,
    headers: &mut IndexMap<String, String>,
    params: &mut FormParams,
) -> Result<(), McpFailure> {
    let secret = information
        .client_secret
        .as_deref()
        .filter(|secret| !secret.is_empty());
    if method == ClientAuthMethod::ClientSecretBasic {
        let secret = secret
            .ok_or_else(|| McpFailure::other("client_secret_basic requires a client secret"))?;
        headers.insert(
            "authorization".into(),
            format!(
                "Basic {}",
                STANDARD.encode(format!("{}:{secret}", information.client_id))
            ),
        );
    } else {
        params.set("client_id", information.client_id.clone());
        if method == ClientAuthMethod::ClientSecretPost
            && let Some(secret) = secret
        {
            params.set("client_secret", secret);
        }
    }
    Ok(())
}

struct Pkce {
    verifier: String,
    challenge: String,
}

fn pkce() -> Pkce {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Pkce {
        verifier,
        challenge,
    }
}

pub(crate) fn set_query_param(url: &mut Url, name: &str, value: &str) {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if let Some(position) = pairs.iter().position(|(key, _)| key == name) {
        pairs[position].1 = value.to_owned();
        let mut index = 0;
        pairs.retain(|(key, _)| {
            index += 1;
            index - 1 <= position || key != name
        });
    } else {
        pairs.push((name.to_owned(), value.to_owned()));
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
}

pub struct StartAuthorizationOptions<'a> {
    pub metadata: Option<&'a AuthorizationServerMetadata>,
    pub client_information: &'a OAuthClientInformation,
    pub redirect_url: &'a str,
    pub scope: Option<&'a str>,
    pub state: Option<&'a str>,
    pub resource: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub struct StartedAuthorization {
    pub authorization_url: Url,
    pub code_verifier: String,
}

pub fn start_authorization(
    authorization_server_url: &str,
    options: &StartAuthorizationOptions<'_>,
) -> Result<StartedAuthorization, McpFailure> {
    let metadata = options.metadata;
    if let Some(metadata) = metadata
        && !metadata
            .response_types_supported
            .iter()
            .any(|kind| kind == "code")
    {
        return Err(McpFailure::other(
            "Authorization server does not support authorization codes",
        ));
    }
    if let Some(methods) =
        metadata.and_then(|metadata| metadata.code_challenge_methods_supported.as_ref())
        && !methods.iter().any(|method| method == "S256")
    {
        return Err(McpFailure::other(
            "Authorization server does not support PKCE S256",
        ));
    }
    let mut url = match metadata {
        Some(metadata) => parse_url(&metadata.authorization_endpoint)?,
        None => parse_url(authorization_server_url)?
            .join("/authorize")
            .map_err(|_| McpFailure::Network("Invalid URL".into()))?,
    };
    if !is_http_url(&url) {
        return Err(McpFailure::other(format!(
            "Invalid authorization endpoint {url}"
        )));
    }
    let Pkce {
        verifier,
        challenge,
    } = pkce();
    set_query_param(&mut url, "response_type", "code");
    set_query_param(&mut url, "client_id", &options.client_information.client_id);
    set_query_param(&mut url, "code_challenge", &challenge);
    set_query_param(&mut url, "code_challenge_method", "S256");
    set_query_param(&mut url, "redirect_uri", options.redirect_url);
    if let Some(state) = options.state.filter(|state| !state.is_empty()) {
        set_query_param(&mut url, "state", state);
    }
    if let Some(scope) = options.scope.filter(|scope| !scope.is_empty()) {
        set_query_param(&mut url, "scope", scope);
        if scope
            .split_whitespace()
            .any(|item| item == "offline_access")
        {
            set_query_param(&mut url, "prompt", "consent");
        }
    }
    if let Some(resource) = options.resource.filter(|resource| !resource.is_empty()) {
        set_query_param(&mut url, "resource", resource);
    }
    Ok(StartedAuthorization {
        authorization_url: url,
        code_verifier: verifier,
    })
}

async fn token_request(
    authorization_server_url: &str,
    options: &TokenRequestOptions<'_>,
    mut params: FormParams,
) -> Result<OAuthTokens, McpFailure> {
    let url = match options.metadata {
        Some(metadata) => secure_endpoint(&metadata.token_endpoint)?,
        None => secure_endpoint(
            parse_url(authorization_server_url)?
                .join("/token")
                .map_err(|_| McpFailure::Network("Invalid URL".into()))?
                .as_str(),
        )?,
    };
    let mut headers = IndexMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert(
        "content-type".to_owned(),
        "application/x-www-form-urlencoded".to_owned(),
    );
    if let Some(resource) = options
        .resource
        .as_deref()
        .filter(|resource| !resource.is_empty())
    {
        params.set("resource", resource);
    }
    let mut customized = false;
    if let Some(provider) = options.provider
        && let Some(authenticate) =
            provider.add_client_authentication(&mut headers, &mut params, &url, options.metadata)
    {
        authenticate.await?;
        customized = true;
    }
    if !customized {
        let supported = options
            .metadata
            .and_then(|metadata| metadata.token_endpoint_auth_methods_supported.clone())
            .unwrap_or_default();
        apply_client_authentication(
            select_client_auth_method(options.client_information, &supported),
            options.client_information,
            &mut headers,
            &mut params,
        )?;
    }
    let mut response = send(
        options.fetch,
        McpHttpRequest {
            method: "POST".into(),
            url,
            headers,
            body: Some(params.encode()),
            signal: options.signal.clone(),
        },
    )
    .await?;
    let text = read_text(&mut response).await?;
    let value: Option<Value> = serde_json::from_str(&text).ok();
    if let Some(Value::Object(object)) = &value
        && let Some(Value::String(code)) = object.get("error")
    {
        let description = match object.get("error_description") {
            Some(Value::String(description)) => description.clone(),
            _ => code.clone(),
        };
        let uri = match object.get("error_uri") {
            Some(Value::String(uri)) => Some(uri.clone()),
            _ => None,
        };
        return Err(OAuthFailure::protocol(code.clone(), description, uri).into());
    }
    if !response.ok() {
        return Err(OAuthFailure::protocol(
            "server_error",
            format!("HTTP {}: {text}", response.status),
            None,
        )
        .into());
    }
    parse_oauth_tokens(&value.unwrap_or(Value::Null))
}

pub struct RegisterClientOptions<'a> {
    pub metadata: Option<&'a AuthorizationServerMetadata>,
    pub client_metadata: &'a OAuthClientMetadata,
    pub scope: Option<&'a str>,
    pub fetch: &'a SharedFetch,
    pub signal: Option<AbortSignal>,
}

pub async fn register_client(
    authorization_server_url: &str,
    options: &RegisterClientOptions<'_>,
) -> Result<OAuthClientInformation, McpFailure> {
    let endpoint = options
        .metadata
        .and_then(|metadata| metadata.registration_endpoint.as_deref());
    if options.metadata.is_some() && endpoint.is_none() {
        return Err(McpFailure::other(
            "Authorization server does not support dynamic client registration",
        ));
    }
    let url = match endpoint {
        Some(endpoint) => parse_url(endpoint)?,
        None => parse_url(authorization_server_url)?
            .join("/register")
            .map_err(|_| McpFailure::Network("Invalid URL".into()))?,
    };
    let mut body: Map<String, Value> = match serde_json::to_value(options.client_metadata) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let derived = options
        .client_metadata
        .application_type
        .clone()
        .unwrap_or_else(|| application_type(&options.client_metadata.redirect_uris).to_owned());
    body.insert("application_type".into(), Value::String(derived));
    if let Some(scope) = options.scope.filter(|scope| !scope.is_empty()) {
        body.insert("scope".into(), Value::String(scope.to_owned()));
    }
    let mut headers = IndexMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let mut response = send(
        options.fetch,
        McpHttpRequest {
            method: "POST".into(),
            url,
            headers,
            body: Some(Value::Object(body).to_string()),
            signal: options.signal.clone(),
        },
    )
    .await?;
    if !response.ok() {
        let status = response.status;
        return Err(OAuthFailure::Registration {
            status,
            body: read_text(&mut response).await?,
        }
        .into());
    }
    parse_client_information(&read_json(&mut response).await?)
}

pub struct ExchangeCodeOptions<'a> {
    pub request: TokenRequestOptions<'a>,
    pub code: String,
    pub code_verifier: String,
    pub redirect_url: String,
}

pub async fn exchange_authorization_code(
    authorization_server_url: &str,
    options: &ExchangeCodeOptions<'_>,
) -> Result<OAuthTokens, McpFailure> {
    let mut params = FormParams::new();
    params.set("grant_type", "authorization_code");
    params.set("code", options.code.clone());
    params.set("code_verifier", options.code_verifier.clone());
    params.set("redirect_uri", options.redirect_url.clone());
    token_request(authorization_server_url, &options.request, params).await
}

pub async fn refresh_authorization(
    authorization_server_url: &str,
    options: &TokenRequestOptions<'_>,
    refresh_token: &str,
) -> Result<OAuthTokens, McpFailure> {
    let mut params = FormParams::new();
    params.set("grant_type", "refresh_token");
    params.set("refresh_token", refresh_token);
    let mut tokens = token_request(authorization_server_url, options, params).await?;
    if tokens.refresh_token.is_none() {
        tokens.refresh_token = Some(refresh_token.to_owned());
    }
    Ok(tokens)
}

fn with_scope(mut tokens: OAuthTokens, scope: Option<&str>) -> OAuthTokens {
    if tokens.scope.is_none()
        && let Some(scope) = scope.filter(|scope| !scope.is_empty())
    {
        tokens.scope = Some(scope.to_owned());
    }
    tokens
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

/// Scopes of all lists, each once, in order.
pub(crate) fn unique_scopes(scopes: &[Option<&str>]) -> Option<String> {
    let mut merged: Vec<&str> = Vec::new();
    for scope in scopes.iter().flatten() {
        for item in scope.split_whitespace() {
            if !merged.contains(&item) {
                merged.push(item);
            }
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged.join(" "))
    }
}

/// Scopes for a step-up authorization: the challenged scopes plus the ones granted so far, since a
/// challenge may list only the missing scopes and a token with just those would lose access the old
/// one had (SEP-2350). Without challenged scopes, `None` lets the flow pick its default.
pub fn step_up_scope(granted: Option<&str>, challenged: Option<&str>) -> Option<String> {
    let challenged = non_empty(challenged)?;
    Some(unique_scopes(&[granted, Some(challenged)]).unwrap_or_default())
}

#[derive(Default)]
struct FlowUse {
    stored_client_id: Option<String>,
}

async fn run_flow(
    provider: &dyn OAuthClientProvider,
    options: &OAuthFlowOptions,
    fetch: &SharedFetch,
    flow_use: &mut FlowUse,
) -> Result<OAuthFlowResult, McpFailure> {
    let metadata_url = options
        .authorization_server_metadata_url
        .as_ref()
        .map(|url| secure_endpoint(url.as_str()))
        .transpose()?;
    let cached = if metadata_url.is_some() {
        None
    } else {
        provider.discovery_state().await?
    };
    let discovered = match cached.filter(|cached| !cached.authorization_server_url.is_empty()) {
        Some(cached) => OAuthServerInfo {
            authorization_server_metadata: match cached.authorization_server_metadata {
                Some(metadata) => Some(metadata),
                None => {
                    discover_authorization_server_metadata(
                        &cached.authorization_server_url,
                        fetch,
                        &AuthorizationServerDiscoveryOptions {
                            protocol_version: None,
                            skip_issuer_validation: options.skip_issuer_validation,
                            signal: options.signal.clone(),
                        },
                    )
                    .await?
                }
            },
            authorization_server_url: cached.authorization_server_url,
            resource_metadata: cached.resource_metadata,
        },
        None => {
            discover_oauth_server_info(
                &options.server_url,
                fetch,
                &OAuthServerInfoOptions {
                    resource_metadata_url: options.resource_metadata_url.clone(),
                    authorization_server_metadata_url: metadata_url.clone(),
                    skip_issuer_validation: options.skip_issuer_validation,
                    signal: options.signal.clone(),
                },
            )
            .await?
        }
    };
    if metadata_url.is_none() {
        provider
            .save_discovery_state(OAuthDiscoveryState {
                authorization_server_url: discovered.authorization_server_url.clone(),
                authorization_server_metadata: discovered.authorization_server_metadata.clone(),
                resource_metadata: discovered.resource_metadata.clone(),
                resource_metadata_url: options
                    .resource_metadata_url
                    .as_ref()
                    .map(|url| url.to_string()),
            })
            .await?;
    }
    let metadata = discovered.authorization_server_metadata.as_ref();
    let resource = select_resource(&options.server_url, discovered.resource_metadata.as_ref())?;
    let scope: Option<String> = non_empty(options.scope.as_deref())
        .map(str::to_owned)
        .or_else(|| {
            discovered
                .resource_metadata
                .as_ref()
                .and_then(|metadata| metadata.scopes_supported.as_ref())
                .map(|scopes| scopes.join(" "))
                .filter(|scope| !scope.is_empty())
        })
        .or_else(|| {
            provider
                .client_metadata()
                .scope
                .filter(|scope| !scope.is_empty())
        });
    let stored = provider.client_information().await?;
    flow_use.stored_client_id = stored.as_ref().map(|client| client.client_id.clone());
    let client_document = if stored.is_some() {
        None
    } else {
        provider.client_metadata_document(metadata)?
    };
    if let Some(document) = &client_document {
        let url = parse_url(&document.url)?;
        if url.scheme() != "https" || url.path() == "/" {
            return Err(McpFailure::other("Invalid OAuth client metadata URL"));
        }
    }
    let redirect_url = client_document.as_ref().map_or_else(
        || provider.redirect_url(),
        |document| document.redirect_url.clone(),
    );
    if options.authorization_code.is_some()
        && let Some(expected) = &options.authorization_redirect_url
        && &redirect_url != expected
    {
        return Err(McpFailure::other(format!(
            "The code exchange would use the redirect URI {redirect_url}, but the authorization request used {expected}"
        )));
    }
    let client = match stored {
        Some(stored) => stored,
        None => match client_document {
            Some(document) => OAuthClientInformation::new(document.url),
            None => {
                if options.refresh_only {
                    return Ok(OAuthFlowResult::Redirect);
                }
                if options.authorization_code.is_some() {
                    return Err(McpFailure::other(
                        "OAuth client information is missing during code exchange: the authorization request's client was removed, or the client settings changed",
                    ));
                }
                if !provider.persists_client_information() {
                    return Err(McpFailure::other(
                        "OAuth client information cannot be persisted",
                    ));
                }
                let client_metadata = provider.client_metadata();
                let registered = register_client(
                    &discovered.authorization_server_url,
                    &RegisterClientOptions {
                        metadata,
                        client_metadata: &client_metadata,
                        scope: scope.as_deref(),
                        fetch,
                        signal: options.signal.clone(),
                    },
                )
                .await?;
                provider.save_client_information(registered.clone()).await?;
                registered
            }
        },
    };
    let token_options = TokenRequestOptions {
        metadata,
        client_information: &client,
        resource: resource.clone(),
        provider: Some(provider),
        fetch,
        signal: options.signal.clone(),
    };
    if let Some(code) = &options.authorization_code {
        let iss = options.iss.as_deref();
        let iss_supported = metadata.is_some_and(|metadata| {
            metadata.authorization_response_iss_parameter_supported == Some(true)
        });
        if (iss.is_some() || iss_supported)
            && iss != metadata.map(|metadata| metadata.issuer.as_str())
        {
            return Err(OAuthFailure::issuer_mismatch(
                metadata.map(|metadata| metadata.issuer.as_str()),
                iss,
            )
            .into());
        }
        let tokens = exchange_authorization_code(
            &discovered.authorization_server_url,
            &ExchangeCodeOptions {
                request: token_options,
                code: code.clone(),
                code_verifier: provider.code_verifier().await?,
                redirect_url,
            },
        )
        .await?;
        provider
            .save_tokens(with_scope(tokens, scope.as_deref()))
            .await?;
        return Ok(OAuthFlowResult::Authorized);
    }
    let existing = if options.skip_refresh {
        None
    } else {
        provider.tokens().await?
    };
    if let Some(refresh_token) = existing
        .as_ref()
        .and_then(|tokens| tokens.refresh_token.as_deref())
    {
        match refresh_authorization(
            &discovered.authorization_server_url,
            &token_options,
            refresh_token,
        )
        .await
        {
            Ok(tokens) => {
                provider
                    .save_tokens(with_scope(
                        tokens,
                        existing.as_ref().and_then(|tokens| tokens.scope.as_deref()),
                    ))
                    .await?;
                return Ok(OAuthFlowResult::Authorized);
            }
            Err(error) => {
                if options.signal.as_ref().is_some_and(AbortSignal::is_aborted)
                    || matches!(
                        error.as_oauth(),
                        Some(OAuthFailure::InsecureEndpoint { .. })
                    )
                {
                    return Err(error);
                }
                if let Some(OAuthFailure::Protocol { code, .. }) = error.as_oauth()
                    && code != "server_error"
                {
                    return Err(error);
                }
            }
        }
    }
    if options.refresh_only {
        return Ok(OAuthFlowResult::Redirect);
    }
    let state = provider.state().await?;
    let authorization = start_authorization(
        &discovered.authorization_server_url,
        &StartAuthorizationOptions {
            metadata,
            client_information: &client,
            redirect_url: &redirect_url,
            scope: scope.as_deref(),
            state: state.as_deref(),
            resource: resource.as_deref(),
        },
    )?;
    provider
        .save_code_verifier(authorization.code_verifier)
        .await?;
    provider
        .redirect_to_authorization(authorization.authorization_url)
        .await?;
    Ok(OAuthFlowResult::Redirect)
}

pub async fn authorize_mcp(
    provider: &dyn OAuthClientProvider,
    options: &OAuthFlowOptions,
) -> Result<OAuthFlowResult, McpFailure> {
    let fetch = match &options.fetch {
        Some(fetch) => fetch.clone(),
        None => default_fetch()?,
    };
    let mut flow_use = FlowUse::default();
    let error = match run_flow(provider, options, &fetch, &mut flow_use).await {
        Ok(result) => return Ok(result),
        Err(error) => error,
    };
    let code = match error.as_oauth() {
        Some(OAuthFailure::Protocol { code, .. }) => code.as_str(),
        _ => return Err(error),
    };
    if code == "invalid_client" || code == "unauthorized_client" {
        if options.refresh_only {
            let current = provider
                .client_information()
                .await?
                .map(|client| client.client_id);
            if current == flow_use.stored_client_id {
                for kind in [
                    InvalidateKind::Client,
                    InvalidateKind::Tokens,
                    InvalidateKind::Discovery,
                ] {
                    provider.invalidate_credentials(kind).await?;
                }
            }
        } else {
            provider.invalidate_credentials(InvalidateKind::All).await?;
        }
        return run_flow(provider, options, &fetch, &mut FlowUse::default()).await;
    }
    if code == "invalid_grant" {
        provider
            .invalidate_credentials(InvalidateKind::Tokens)
            .await?;
        return run_flow(provider, options, &fetch, &mut FlowUse::default()).await;
    }
    Err(error)
}

type InFlight = Shared<BoxFuture<'static, Result<(), McpFailure>>>;

struct AdaptedOAuthProvider {
    provider: Arc<dyn OAuthClientProvider>,
    in_flight: Arc<Mutex<Option<InFlight>>>,
}

/// Auth provider for `StreamableHttpTransport`. After a 401 it refreshes the tokens, or fails with
/// `McpOAuthAuthorizationRequiredError` when the user has to authorize (again). Concurrent 401s share
/// one refresh, and a request whose token was already replaced is just retried: with rotating refresh
/// tokens, a second refresh with the old refresh token would fail and discard the new grant.
pub fn adapt_oauth_provider(provider: Arc<dyn OAuthClientProvider>) -> Arc<dyn AuthProvider> {
    Arc::new(AdaptedOAuthProvider {
        provider,
        in_flight: Arc::default(),
    })
}

impl AuthProvider for AdaptedOAuthProvider {
    fn token(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            self.provider
                .tokens()
                .await
                .ok()
                .flatten()
                .map(|tokens| tokens.access_token)
        })
    }

    fn handles_unauthorized(&self) -> bool {
        true
    }

    fn on_unauthorized(
        &self,
        context: UnauthorizedContext,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            let challenge = parse_www_authenticate(context.www_authenticate.as_deref());
            let insufficient_scope = challenge.error.as_deref() == Some("insufficient_scope");
            let busy = self
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some();
            if !insufficient_scope
                && !busy
                && let Some(rejected) = &context.token
            {
                let current = self
                    .provider
                    .tokens()
                    .await?
                    .map(|tokens| tokens.access_token);
                if current.as_ref().is_some_and(|current| current != rejected) {
                    return Ok(());
                }
            }
            let shared = {
                let mut slot = self
                    .in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match slot.as_ref() {
                    Some(running) => running.clone(),
                    None => {
                        let provider = self.provider.clone();
                        let in_flight = self.in_flight.clone();
                        let task: BoxFuture<'static, Result<(), McpFailure>> =
                            Box::pin(async move {
                                let result = async {
                                    let granted = if insufficient_scope {
                                        provider.tokens().await?
                                    } else {
                                        None
                                    };
                                    let scope = if insufficient_scope {
                                        step_up_scope(
                                            granted
                                                .as_ref()
                                                .and_then(|tokens| tokens.scope.as_deref()),
                                            challenge.scope.as_deref(),
                                        )
                                    } else {
                                        challenge.scope.clone()
                                    };
                                    let result = authorize_mcp(
                                        provider.as_ref(),
                                        &OAuthFlowOptions {
                                            server_url: context.server_url.to_string(),
                                            resource_metadata_url: challenge
                                                .resource_metadata_url
                                                .clone(),
                                            scope,
                                            fetch: Some(context.fetch.clone()),
                                            skip_refresh: insufficient_scope,
                                            ..OAuthFlowOptions::default()
                                        },
                                    )
                                    .await?;
                                    if result == OAuthFlowResult::Redirect {
                                        return Err(OAuthFailure::AuthorizationRequired.into());
                                    }
                                    Ok(())
                                }
                                .await;
                                *in_flight.lock().unwrap_or_else(PoisonError::into_inner) = None;
                                result
                            });
                        let shared = task.shared();
                        *slot = Some(shared.clone());
                        shared
                    }
                }
            };
            shared.await
        })
    }
}
