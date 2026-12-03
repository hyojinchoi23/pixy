//! Adapted from modelcontextprotocol/typescript-sdk v1.29.0 src/client/auth.ts.
//! Copyright (c) 2024 Anthropic, PBC. Licensed under MIT; see THIRD_PARTY_NOTICES/.
//! Modified to remove Zod/CORS shims and enforce authorization-server issuer validation.

use std::sync::Arc;

use futures::StreamExt;
use indexmap::IndexMap;
use regex::RegexBuilder;
use serde_json::Value;
use url::Url;

use crate::abort::{AbortSignal, DEFAULT_ABORT_REASON};
use crate::auth_provider::{
    McpFetch, McpHttpRequest, McpHttpResponse, ReqwestMcpFetch, SharedFetch,
};
use crate::oauth::errors::OAuthFailure;
use crate::oauth::types::{
    AuthorizationServerMetadata, OAuthChallenge, OAuthProtectedResourceMetadata, OAuthServerInfo,
    parse_authorization_server_metadata, parse_protected_resource_metadata,
};
use crate::protocol::jsonrpc::McpFailure;
use crate::protocol::types::LATEST_PROTOCOL_VERSION;

pub(crate) fn default_fetch() -> Result<SharedFetch, McpFailure> {
    Ok(Arc::new(ReqwestMcpFetch::with_config(&Default::default())?))
}

pub(crate) fn parse_url(value: &str) -> Result<Url, McpFailure> {
    Url::parse(value).map_err(|_| McpFailure::Network("Invalid URL".into()))
}

pub(crate) async fn send(
    fetch: &SharedFetch,
    request: McpHttpRequest,
) -> Result<McpHttpResponse, McpFailure> {
    if let Some(signal) = request.signal.as_ref().filter(|signal| signal.is_aborted()) {
        return Err(McpFailure::Abort(
            signal
                .reason()
                .unwrap_or_else(|| DEFAULT_ABORT_REASON.into()),
        ));
    }
    McpFetch::fetch(fetch.as_ref(), request).await
}

pub(crate) async fn read_text(response: &mut McpHttpResponse) -> Result<String, McpFailure> {
    let Some(mut body) = response.body.take() else {
        return Ok(String::new());
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk?);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) async fn read_json(response: &mut McpHttpResponse) -> Result<Value, McpFailure> {
    let text = read_text(response).await?;
    serde_json::from_str(&text).map_err(|error| McpFailure::other(error.to_string()))
}

/// 4xx and 502 mean "not here", so discovery tries the next candidate URL.
fn is_discovery_miss(status: u16) -> bool {
    (400..500).contains(&status) || status == 502
}

/// Path suffix for `/.well-known/<kind><path>`; empty for the root path.
fn path_suffix(pathname: &str) -> &str {
    pathname.strip_suffix('/').unwrap_or(pathname)
}

fn field(header: &str, name: &str) -> Option<String> {
    let pattern = format!(r#"(?:^|[,\s]){name}=(?:"([^"]*)"|([^\s,]+))"#);
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()
        .ok()?;
    let captures = regex.captures(header)?;
    captures
        .get(1)
        .map(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .or_else(|| captures.get(2).map(|value| value.as_str()))
        .map(str::to_owned)
}

pub fn parse_www_authenticate(header: Option<&str>) -> OAuthChallenge {
    let Some(header) = header.filter(|header| !header.is_empty()) else {
        return OAuthChallenge::default();
    };
    let trimmed = header.trim_start_matches(crate::js::is_js_whitespace);
    let scheme = trimmed
        .split(crate::js::is_js_whitespace)
        .next()
        .unwrap_or("")
        .to_lowercase();
    if scheme != "bearer" && scheme != "dpop" {
        return OAuthChallenge::default();
    }
    OAuthChallenge {
        resource_metadata_url: field(header, "resource_metadata")
            .and_then(|value| Url::parse(&value).ok()),
        scope: field(header, "scope"),
        error: field(header, "error"),
        error_description: field(header, "error_description"),
    }
}

async fn fetch_metadata(
    url: &Url,
    fetch: &SharedFetch,
    protocol_version: &str,
    signal: Option<&AbortSignal>,
) -> Result<McpHttpResponse, McpFailure> {
    let mut headers = IndexMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert(
        "mcp-protocol-version".to_owned(),
        protocol_version.to_owned(),
    );
    send(
        fetch,
        McpHttpRequest {
            method: "GET".into(),
            url: url.clone(),
            headers,
            body: None,
            signal: signal.cloned(),
        },
    )
    .await
}

#[derive(Clone, Default)]
pub struct ProtectedResourceOptions {
    pub resource_metadata_url: Option<Url>,
    pub protocol_version: Option<String>,
    pub signal: Option<AbortSignal>,
}

fn origin_url(url: &Url) -> Result<Url, McpFailure> {
    parse_url(&url.origin().ascii_serialization())
}

pub async fn discover_protected_resource_metadata(
    server_url: &str,
    fetch: &SharedFetch,
    options: &ProtectedResourceOptions,
) -> Result<OAuthProtectedResourceMetadata, McpFailure> {
    let server = parse_url(server_url)?;
    let version = options
        .protocol_version
        .as_deref()
        .unwrap_or(LATEST_PROTOCOL_VERSION);
    let origin = origin_url(&server)?;
    let first = match &options.resource_metadata_url {
        Some(url) => url.clone(),
        None => origin
            .join(&format!(
                "/.well-known/oauth-protected-resource{}",
                path_suffix(server.path())
            ))
            .map_err(|_| McpFailure::Network("Invalid URL".into()))?,
    };
    let mut response = fetch_metadata(&first, fetch, version, options.signal.as_ref()).await?;
    if options.resource_metadata_url.is_none()
        && server.path() != "/"
        && is_discovery_miss(response.status)
    {
        response.discard();
        let fallback = origin
            .join("/.well-known/oauth-protected-resource")
            .map_err(|_| McpFailure::Network("Invalid URL".into()))?;
        response = fetch_metadata(&fallback, fetch, version, options.signal.as_ref()).await?;
    }
    if !response.ok() {
        response.discard();
        return Err(McpFailure::other(format!(
            "HTTP {} loading OAuth protected resource metadata",
            response.status
        )));
    }
    parse_protected_resource_metadata(&read_json(&mut response).await?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryKind {
    Oauth,
    Oidc,
}

pub fn build_authorization_server_discovery_urls(
    authorization_server_url: &str,
) -> Result<Vec<(Url, DiscoveryKind)>, McpFailure> {
    let issuer = parse_url(authorization_server_url)?;
    let origin = origin_url(&issuer)?;
    let path = path_suffix(issuer.path());
    let join = |text: String| {
        origin
            .join(&text)
            .map_err(|_| McpFailure::Network("Invalid URL".into()))
    };
    let mut urls = vec![
        (
            join(format!("/.well-known/oauth-authorization-server{path}"))?,
            DiscoveryKind::Oauth,
        ),
        (
            join(format!("/.well-known/openid-configuration{path}"))?,
            DiscoveryKind::Oidc,
        ),
    ];
    if !path.is_empty() {
        urls.push((
            join(format!("{path}/.well-known/openid-configuration"))?,
            DiscoveryKind::Oidc,
        ));
    }
    Ok(urls)
}

#[derive(Clone, Default)]
pub struct AuthorizationServerDiscoveryOptions {
    pub protocol_version: Option<String>,
    pub skip_issuer_validation: bool,
    pub signal: Option<AbortSignal>,
}

pub async fn discover_authorization_server_metadata(
    authorization_server_url: &str,
    fetch: &SharedFetch,
    options: &AuthorizationServerDiscoveryOptions,
) -> Result<Option<AuthorizationServerMetadata>, McpFailure> {
    let version = options
        .protocol_version
        .as_deref()
        .unwrap_or(LATEST_PROTOCOL_VERSION);
    for (url, _) in build_authorization_server_discovery_urls(authorization_server_url)? {
        let mut response = fetch_metadata(&url, fetch, version, options.signal.as_ref()).await?;
        if !response.ok() {
            response.discard();
            if is_discovery_miss(response.status) {
                continue;
            }
            return Err(McpFailure::other(format!(
                "HTTP {} loading authorization server metadata from {url}",
                response.status
            )));
        }
        let metadata = parse_authorization_server_metadata(&read_json(&mut response).await?)?;
        if !options.skip_issuer_validation {
            let trim = |value: &str| value.strip_suffix('/').unwrap_or(value).to_owned();
            if trim(&metadata.issuer) != trim(authorization_server_url) {
                return Err(OAuthFailure::issuer_mismatch(
                    Some(authorization_server_url),
                    Some(&metadata.issuer),
                )
                .into());
            }
        }
        return Ok(Some(metadata));
    }
    Ok(None)
}

#[derive(Clone, Default)]
pub struct OAuthServerInfoOptions {
    pub resource_metadata_url: Option<Url>,
    /// Metadata document to use instead of discovery. It is trusted as configured, so its issuer is not checked.
    pub authorization_server_metadata_url: Option<Url>,
    pub skip_issuer_validation: bool,
    pub signal: Option<AbortSignal>,
}

pub async fn discover_oauth_server_info(
    server_url: &str,
    fetch: &SharedFetch,
    options: &OAuthServerInfoOptions,
) -> Result<OAuthServerInfo, McpFailure> {
    let resource_metadata = match discover_protected_resource_metadata(
        server_url,
        fetch,
        &ProtectedResourceOptions {
            resource_metadata_url: options.resource_metadata_url.clone(),
            protocol_version: None,
            signal: options.signal.clone(),
        },
    )
    .await
    {
        Ok(metadata) => Some(metadata),
        Err(error @ McpFailure::Network(_)) => return Err(error),
        Err(_) => None,
    };
    if let Some(url) = &options.authorization_server_metadata_url {
        let mut response =
            fetch_metadata(url, fetch, LATEST_PROTOCOL_VERSION, options.signal.as_ref()).await?;
        if !response.ok() {
            response.discard();
            return Err(McpFailure::other(format!(
                "HTTP {} loading authorization server metadata from {url}",
                response.status
            )));
        }
        let metadata = parse_authorization_server_metadata(&read_json(&mut response).await?)?;
        return Ok(OAuthServerInfo {
            authorization_server_url: metadata.issuer.clone(),
            authorization_server_metadata: Some(metadata),
            resource_metadata,
        });
    }
    let authorization_server_url = match resource_metadata
        .as_ref()
        .and_then(|metadata| metadata.authorization_servers.as_ref())
        .and_then(|servers| servers.first())
    {
        Some(first) => first.clone(),
        None => parse_url(server_url)?
            .join("/")
            .map_err(|_| McpFailure::Network("Invalid URL".into()))?
            .to_string(),
    };
    let authorization_server_metadata = discover_authorization_server_metadata(
        &authorization_server_url,
        fetch,
        &AuthorizationServerDiscoveryOptions {
            protocol_version: None,
            skip_issuer_validation: options.skip_issuer_validation,
            signal: options.signal.clone(),
        },
    )
    .await?;
    Ok(OAuthServerInfo {
        authorization_server_url,
        authorization_server_metadata,
        resource_metadata,
    })
}

pub fn resource_url_from_server_url(value: &str) -> Result<Url, McpFailure> {
    let mut url = parse_url(value)?;
    url.set_fragment(None);
    Ok(url)
}

pub fn select_resource(
    server_url: &str,
    metadata: Option<&OAuthProtectedResourceMetadata>,
) -> Result<Option<String>, McpFailure> {
    let Some(metadata) = metadata else {
        return Ok(None);
    };
    let requested = resource_url_from_server_url(server_url)?;
    let configured = parse_url(&metadata.resource)?;
    let mismatch = || {
        McpFailure::other(format!(
            "Protected resource {} does not match MCP server {requested}",
            metadata.resource
        ))
    };
    if requested.origin() != configured.origin() {
        return Err(mismatch());
    }
    let with_slash = |path: &str| {
        if path.ends_with('/') {
            path.to_owned()
        } else {
            format!("{path}/")
        }
    };
    if !with_slash(requested.path()).starts_with(&with_slash(configured.path())) {
        return Err(mismatch());
    }
    Ok(Some(metadata.resource.clone()))
}
