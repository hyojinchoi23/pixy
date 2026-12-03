//! The shared `mcpServers` shape as a JSON Schema (pixy-schema builders): the source of this package's
//! configuration types, and the parts an application composes into a published schema for its own
//! config file.
//!
//! `validate_mcp_server_config` in `config.rs` stays the trust boundary: it keeps unknown fields for the
//! application and enforces the cross-field rules a schema cannot express (transport selection, port
//! agreement, `cimd` restrictions). The assembled entry schemas are closed, which published schemas
//! want so editors flag mistyped keys; an application that adds fields of its own spreads the
//! property maps into its own objects.

use indexmap::IndexMap;
use pixy_schema::{
    Object, Properties, Schema, Value, arr, bool, int, lit, map, num, obj, opt, r#str, union,
};
use serde::{Deserialize, Serialize};
use serde_json::Number;

use crate::protocol::types::STATELESS_PROTOCOL_VERSION;

const LOOPBACK_URL: &str = "(localhost|127\\.0\\.0\\.1|\\[::1\\])";

fn options<const N: usize>(entries: [(&str, Value); N]) -> Object {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn described(text: &str) -> Object {
    options([("description", Value::from(text))])
}

fn properties<const N: usize>(entries: [(&str, pixy_schema::Optional); N]) -> Properties {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// Fields every server entry may have.
pub fn mcp_server_base_properties() -> Properties {
    properties([
        (
            "description",
            opt(r#str(described("What the server offers, in a sentence."))),
        ),
        (
            "enabled",
            opt(bool(options([
                (
                    "description",
                    Value::from("Set to false to keep the entry without connecting."),
                ),
                ("default", Value::Bool(true)),
            ]))),
        ),
        (
            "timeout",
            opt(num(options([
                ("exclusiveMinimum", Value::Number(0.0)),
                (
                    "description",
                    Value::from("Per-request timeout in seconds."),
                ),
            ]))),
        ),
        (
            "protocol",
            opt(union(
                vec![
                    lit(
                        Value::from("auto"),
                        described(
                            "initialize, and the stateless revision only for servers that reject it (default).",
                        ),
                    ),
                    lit(
                        Value::from(STATELESS_PROTOCOL_VERSION),
                        described("Only the stateless revision, also for servers that speak both."),
                    ),
                ],
                options([
                    ("description", Value::from("MCP protocol revision to use.")),
                    ("default", Value::from("auto")),
                ]),
            )),
        ),
    ])
}

/// OAuth client settings for servers that do not support dynamic client registration.
pub fn mcp_oauth_properties() -> Properties {
    properties([
        (
            "clientId",
            opt(r#str(described(
                "Pre-registered client id. Without it, the application registers a client with the authorization server.",
            ))),
        ),
        (
            "clientSecret",
            opt(r#str(described(
                "As configured; the application decides whether it may reference variables.",
            ))),
        ),
        (
            "callbackPort",
            opt(int(options([
                ("minimum", Value::Number(1.0)),
                ("maximum", Value::Number(65535.0)),
                (
                    "description",
                    Value::from(
                        "Port of the loopback callback server, for clients registered with a fixed redirect URI. Without callbackUrl, the redirect URI is http://127.0.0.1:<port>/callback.",
                    ),
                ),
            ]))),
        ),
        (
            "callbackUrl",
            opt(r#str(options([
                (
                    "pattern",
                    Value::from(format!("^http://{LOOPBACK_URL}(:[0-9]+)?(/[^?#]*)?$").as_str()),
                ),
                (
                    "description",
                    Value::from(
                        "Redirect URI registered for clientId: an http URI on localhost, 127.0.0.1, or [::1] without query or fragment. Without a port, the callback server listens on callbackPort or a free port, which is added to the URI; when both name a port, they must match.",
                    ),
                ),
            ]))),
        ),
        (
            "scope",
            opt(r#str(described(
                "Scopes to request, separated by spaces. Default: the scopes the server advertises.",
            ))),
        ),
        (
            "clientName",
            opt(r#str(options([
                ("pattern", Value::from("\\S")),
                (
                    "description",
                    Value::from(
                        "client_name sent with dynamic client registration. Default: the application's name.",
                    ),
                ),
            ]))),
        ),
        (
            "clientRegistration",
            opt(union(
                vec![
                    lit(
                        Value::from("auto"),
                        described(
                            "The application's Client ID Metadata Document when the authorization server supports them for public clients, otherwise dynamic client registration (default).",
                        ),
                    ),
                    lit(
                        Value::from("dcr"),
                        described("Always dynamic client registration."),
                    ),
                    lit(
                        Value::from("cimd"),
                        described(
                            "Always the Client ID Metadata Document; sign-in fails without support. Cannot be combined with clientId or clientName.",
                        ),
                    ),
                ],
                described("How the application identifies itself without clientId."),
            )),
        ),
        (
            "authServerMetadataUrl",
            opt(r#str(options([
                (
                    "pattern",
                    Value::from(format!("^(https://\\S|http://{LOOPBACK_URL}([:/]|$))").as_str()),
                ),
                (
                    "description",
                    Value::from(
                        "Authorization server metadata document (RFC 8414 or OpenID Connect discovery) to use instead of discovery through the server, for servers that advertise a wrong authorization server or none. The document is trusted as configured. Must use https, except on loopback hosts.",
                    ),
                ),
            ]))),
        ),
    ])
}

pub fn mcp_oauth_schema() -> Schema {
    obj(
        mcp_oauth_properties(),
        described(
            "OAuth client settings for servers that do not support dynamic client registration.",
        ),
    )
}

/// Fields of a server started as a local program that speaks MCP over stdin and stdout.
pub fn mcp_stdio_server_properties() -> Properties {
    properties([
        ("type", opt(lit(Value::from("stdio"), Object::new()))),
        (
            "command",
            r#str(described(
                "One executable, not a shell command string; its arguments go in args.",
            ))
            .into(),
        ),
        (
            "args",
            opt(arr(
                r#str(Object::new()),
                described("Arguments passed to command."),
            )),
        ),
        (
            "env",
            opt(map(
                r#str(Object::new()),
                described(
                    "Added to the environment. The application decides whether values may reference variables (${NAME}).",
                ),
            )),
        ),
        (
            "cwd",
            opt(r#str(described(
                "The application decides what relative paths resolve against.",
            ))),
        ),
    ])
}

/// Fields of a server reached over Streamable HTTP.
pub fn mcp_http_server_properties() -> Properties {
    properties([
        (
            "type",
            opt(union(
                vec![
                    lit(Value::from("http"), Object::new()),
                    lit(Value::from("streamable-http"), Object::new()),
                ],
                Object::new(),
            )),
        ),
        (
            "url",
            r#str(options([
                ("pattern", Value::from("^https?://\\S")),
                (
                    "description",
                    Value::from(
                        "Streamable HTTP endpoint. The legacy SSE transport is not supported.",
                    ),
                ),
            ]))
            .into(),
        ),
        (
            "headers",
            opt(map(
                r#str(Object::new()),
                described(
                    "Sent with every request. The application decides whether values may reference variables.",
                ),
            )),
        ),
        ("oauth", opt(mcp_oauth_schema())),
    ])
}

pub fn mcp_stdio_server_schema() -> Schema {
    let mut all = mcp_stdio_server_properties();
    all.extend(mcp_server_base_properties());
    obj(
        all,
        described("A server started as a local program that speaks MCP over stdin and stdout."),
    )
}

pub fn mcp_http_server_schema() -> Schema {
    let mut all = mcp_http_server_properties();
    all.extend(mcp_server_base_properties());
    obj(all, described("A server reached over Streamable HTTP."))
}

/// OAuth client settings for servers that do not support dynamic client registration.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct McpOAuthConfig {
    #[serde(default, rename = "clientId", skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(
        default,
        rename = "clientSecret",
        skip_serializing_if = "Option::is_none"
    )]
    pub client_secret: Option<String>,
    #[serde(
        default,
        rename = "callbackPort",
        skip_serializing_if = "Option::is_none"
    )]
    pub callback_port: Option<Number>,
    #[serde(
        default,
        rename = "callbackUrl",
        skip_serializing_if = "Option::is_none"
    )]
    pub callback_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(
        default,
        rename = "clientName",
        skip_serializing_if = "Option::is_none"
    )]
    pub client_name: Option<String>,
    #[serde(
        default,
        rename = "clientRegistration",
        skip_serializing_if = "Option::is_none"
    )]
    pub client_registration: Option<String>,
    #[serde(
        default,
        rename = "authServerMetadataUrl",
        skip_serializing_if = "Option::is_none"
    )]
    pub auth_server_metadata_url: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// A server started as a local program that speaks MCP over stdin and stdout.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct McpStdioServerConfig {
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// A server reached over Streamable HTTP.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct McpHttpServerConfig {
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOAuthConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// One entry of the `mcpServers` shape: a stdio or a Streamable HTTP server.
#[derive(Clone, Debug, PartialEq)]
pub enum McpServerConfig {
    Stdio(Box<McpStdioServerConfig>),
    Http(Box<McpHttpServerConfig>),
}
