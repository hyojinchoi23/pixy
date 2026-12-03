//! Adapted from modelcontextprotocol/typescript-sdk v1.29.0.
//! Copyright (c) 2024 Anthropic, PBC. Licensed under MIT; see THIRD_PARTY_NOTICES/.
//! Modified to use dependency-free structural validation.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

use crate::protocol::jsonrpc::McpFailure;

fn failure(message: impl Into<String>) -> McpFailure {
    McpFailure::other(message)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OAuthProtectedResourceMetadata {
    pub resource: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_servers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_supported: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthorizationServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_supported: Option<Vec<String>>,
    pub response_types_supported: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_types_supported: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_challenge_methods_supported: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_metadata_document_supported: Option<bool>,
    /// Whether authorization responses carry an `iss` parameter (RFC 9207).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_response_iss_parameter_supported: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub token_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
}

/// Client metadata of a registration request or response. Fields beyond the typed ones (`client_uri`, `jwks`, ...) travel in `extra`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OAuthClientMetadata {
    pub redirect_uris: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_types: Option<Vec<String>>,
    /// OpenID Connect client type, `native` or `web`. Dynamic client registration derives it from
    /// `redirect_uris` when absent (MCP SEP-837).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A client's identity, with its metadata once it is a registered (full) client.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OAuthClientInformation {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_issued_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_expires_at: Option<f64>,
    #[serde(flatten)]
    pub metadata: Option<OAuthClientMetadata>,
}

impl OAuthClientInformation {
    pub fn new(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            ..Self::default()
        }
    }

    pub fn registered(client_id: impl Into<String>, redirect_uris: Vec<String>) -> Self {
        Self {
            client_id: client_id.into(),
            metadata: Some(OAuthClientMetadata {
                redirect_uris,
                ..OAuthClientMetadata::default()
            }),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthDiscoveryState {
    pub authorization_server_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_server_metadata: Option<AuthorizationServerMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata: Option<OAuthProtectedResourceMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OAuthServerInfo {
    pub authorization_server_url: String,
    pub authorization_server_metadata: Option<AuthorizationServerMetadata>,
    pub resource_metadata: Option<OAuthProtectedResourceMetadata>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OAuthChallenge {
    pub resource_metadata_url: Option<Url>,
    pub scope: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

fn object<'a>(value: &'a Value, name: &str) -> Result<&'a Map<String, Value>, McpFailure> {
    value
        .as_object()
        .ok_or_else(|| failure(format!("Invalid {name}")))
}

fn required_string(value: Option<&Value>, name: &str) -> Result<String, McpFailure> {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        _ => Err(failure(format!("Invalid {name}"))),
    }
}

/// Treats `null` and `""` as absent: servers send them for fields they have no value for, like `scope: ""`.
fn absent(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        Some(_) => false,
    }
}

fn optional_string(value: Option<&Value>, name: &str) -> Result<Option<String>, McpFailure> {
    if absent(value) {
        return Ok(None);
    }
    required_string(value, name).map(Some)
}

fn optional_strings(value: Option<&Value>, name: &str) -> Result<Option<Vec<String>>, McpFailure> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .map(Some)
            .ok_or_else(|| failure(format!("Invalid {name}"))),
        Some(_) => Err(failure(format!("Invalid {name}"))),
    }
}

pub fn is_http_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// Accepts only `http:` and `https:` URLs. Servers supply these URLs, and the authorization endpoint is
/// opened with the platform URL handler, so a `file:` or custom protocol URL would launch local programs.
fn safe_url(value: Option<&Value>, name: &str) -> Result<String, McpFailure> {
    let text = required_string(value, name)?;
    match Url::parse(&text) {
        Ok(url) if is_http_url(&url) => Ok(text),
        _ => Err(failure(format!("Invalid {name}"))),
    }
}

fn optional_url(value: Option<&Value>, name: &str) -> Result<Option<String>, McpFailure> {
    if absent(value) {
        return Ok(None);
    }
    safe_url(value, name).map(Some)
}

fn extras(input: &Map<String, Value>, typed: &[&str]) -> Map<String, Value> {
    input
        .iter()
        .filter(|(key, _)| !typed.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

pub fn parse_protected_resource_metadata(
    value: &Value,
) -> Result<OAuthProtectedResourceMetadata, McpFailure> {
    let input = object(value, "OAuth protected resource metadata")?;
    let authorization_servers =
        optional_strings(input.get("authorization_servers"), "authorization_servers")?
            .map(|urls| {
                urls.into_iter()
                    .map(|url| safe_url(Some(&Value::String(url)), "authorization server URL"))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
    Ok(OAuthProtectedResourceMetadata {
        resource: safe_url(
            input.get("resource"),
            "OAuth protected resource metadata resource",
        )?,
        authorization_servers,
        scopes_supported: optional_strings(input.get("scopes_supported"), "scopes_supported")?,
        extra: extras(
            input,
            &["resource", "authorization_servers", "scopes_supported"],
        ),
    })
}

pub fn parse_authorization_server_metadata(
    value: &Value,
) -> Result<AuthorizationServerMetadata, McpFailure> {
    let input = object(value, "authorization server metadata")?;
    let response_types = optional_strings(
        input.get("response_types_supported"),
        "response_types_supported",
    )?
    .ok_or_else(|| failure("Invalid response_types_supported"))?;
    let flag = |name: &str| input.get(name).and_then(Value::as_bool);
    Ok(AuthorizationServerMetadata {
        issuer: safe_url(input.get("issuer"), "authorization server issuer")?,
        authorization_endpoint: safe_url(
            input.get("authorization_endpoint"),
            "authorization endpoint",
        )?,
        token_endpoint: safe_url(input.get("token_endpoint"), "token endpoint")?,
        registration_endpoint: optional_url(
            input.get("registration_endpoint"),
            "registration endpoint",
        )?,
        scopes_supported: optional_strings(input.get("scopes_supported"), "scopes_supported")?,
        response_types_supported: response_types,
        grant_types_supported: optional_strings(
            input.get("grant_types_supported"),
            "grant_types_supported",
        )?,
        token_endpoint_auth_methods_supported: optional_strings(
            input.get("token_endpoint_auth_methods_supported"),
            "token_endpoint_auth_methods_supported",
        )?,
        code_challenge_methods_supported: optional_strings(
            input.get("code_challenge_methods_supported"),
            "code_challenge_methods_supported",
        )?,
        client_id_metadata_document_supported: flag("client_id_metadata_document_supported"),
        authorization_response_iss_parameter_supported: flag(
            "authorization_response_iss_parameter_supported",
        ),
        extra: extras(
            input,
            &[
                "issuer",
                "authorization_endpoint",
                "token_endpoint",
                "registration_endpoint",
                "scopes_supported",
                "response_types_supported",
                "grant_types_supported",
                "token_endpoint_auth_methods_supported",
                "code_challenge_methods_supported",
                "client_id_metadata_document_supported",
                "authorization_response_iss_parameter_supported",
            ],
        ),
    })
}

fn js_number(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => {
            let trimmed = crate::js::js_trim(text);
            if trimmed.is_empty() {
                0.0
            } else {
                trimmed.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        _ => f64::NAN,
    }
}

pub fn parse_oauth_tokens(value: &Value) -> Result<OAuthTokens, McpFailure> {
    let input = object(value, "OAuth token response")?;
    let expires = match input.get("expires_in") {
        value if absent(value) => None,
        Some(value) => Some(js_number(value)),
        None => None,
    };
    if expires.is_some_and(|expires| !expires.is_finite()) {
        return Err(failure("Invalid expires_in"));
    }
    Ok(OAuthTokens {
        access_token: required_string(input.get("access_token"), "access_token")?,
        token_type: required_string(input.get("token_type"), "token_type")?,
        expires_in: expires,
        scope: optional_string(input.get("scope"), "scope")?,
        refresh_token: optional_string(input.get("refresh_token"), "refresh_token")?,
        id_token: optional_string(input.get("id_token"), "id_token")?,
    })
}

pub fn parse_client_information(value: &Value) -> Result<OAuthClientInformation, McpFailure> {
    let input = object(value, "OAuth client registration response")?;
    let text = |name: &str| input.get(name).and_then(Value::as_str).map(str::to_owned);
    let strings = |name: &str| {
        input.get(name).and_then(Value::as_array).map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
    };
    let number = |name: &str| input.get(name).and_then(Value::as_f64);
    let redirect_uris =
        optional_strings(input.get("redirect_uris"), "redirect_uris")?.unwrap_or_default();
    Ok(OAuthClientInformation {
        client_id: required_string(input.get("client_id"), "client_id")?,
        client_secret: optional_string(input.get("client_secret"), "client_secret")?,
        client_id_issued_at: number("client_id_issued_at"),
        client_secret_expires_at: number("client_secret_expires_at"),
        metadata: Some(OAuthClientMetadata {
            redirect_uris,
            token_endpoint_auth_method: text("token_endpoint_auth_method"),
            grant_types: strings("grant_types"),
            response_types: strings("response_types"),
            application_type: text("application_type"),
            client_name: text("client_name"),
            scope: text("scope"),
            extra: extras(
                input,
                &[
                    "client_id",
                    "client_secret",
                    "client_id_issued_at",
                    "client_secret_expires_at",
                    "redirect_uris",
                    "token_endpoint_auth_method",
                    "grant_types",
                    "response_types",
                    "application_type",
                    "client_name",
                    "scope",
                ],
            ),
        }),
    })
}
