use std::fmt;

/// The OAuth-specific failures of sign-in, discovery, and refresh. Each carries the class name of the original error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OAuthFailure {
    /// An error response of the authorization server (`OAuthError`).
    Protocol {
        code: String,
        message: String,
        error_uri: Option<String>,
    },
    IssuerMismatch {
        /// `None` when no authorization server metadata was discovered.
        expected: Option<String>,
        /// `None` when an authorization response lacks the `iss` parameter its server promised (RFC 9207).
        received: Option<String>,
    },
    InsecureEndpoint {
        endpoint: String,
    },
    Registration {
        status: u16,
        body: String,
    },
    AuthorizationRequired,
    /// Another process holds the refresh lock for the whole wait. `start_mcp_sign_in` then skips the refresh and goes to the browser step.
    RefreshLockBusy,
    SignInCancelled,
}

impl OAuthFailure {
    pub fn protocol(
        code: impl Into<String>,
        message: impl Into<String>,
        error_uri: Option<String>,
    ) -> Self {
        let code = code.into();
        let message = message.into();
        Self::Protocol {
            message: if message.is_empty() {
                code.clone()
            } else {
                message
            },
            code,
            error_uri,
        }
    }

    pub fn issuer_mismatch(expected: Option<&str>, received: Option<&str>) -> Self {
        Self::IssuerMismatch {
            expected: expected.map(str::to_owned),
            received: received.map(str::to_owned),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Protocol { .. } => "OAuthError",
            Self::IssuerMismatch { .. } => "OAuthIssuerMismatchError",
            Self::InsecureEndpoint { .. } => "OAuthInsecureEndpointError",
            Self::Registration { .. } => "OAuthRegistrationError",
            Self::AuthorizationRequired => "McpOAuthAuthorizationRequiredError",
            Self::RefreshLockBusy => "McpRefreshLockBusyError",
            Self::SignInCancelled => "McpSignInCancelledError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Protocol { message, .. } => message.clone(),
            Self::IssuerMismatch { expected, received } => {
                let format = |issuer: &Option<String>| match issuer {
                    None => "none".to_owned(),
                    Some(issuer) => serde_json::Value::String(issuer.clone()).to_string(),
                };
                format!(
                    "OAuth issuer mismatch: expected {}, received {}",
                    format(expected),
                    format(received)
                )
            }
            Self::InsecureEndpoint { endpoint } => {
                format!("Refusing to send OAuth credentials to non-HTTPS endpoint {endpoint}")
            }
            Self::Registration { status, body } => {
                format!("OAuth dynamic client registration failed with status {status}: {body}")
            }
            Self::AuthorizationRequired => {
                "MCP OAuth authorization requires user interaction".into()
            }
            Self::RefreshLockBusy => "Another process is refreshing the MCP server's tokens".into(),
            Self::SignInCancelled => "Sign-in cancelled".into(),
        }
    }
}

impl fmt::Display for OAuthFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for OAuthFailure {}

impl From<OAuthFailure> for crate::protocol::jsonrpc::McpFailure {
    fn from(failure: OAuthFailure) -> Self {
        Self::OAuth(failure)
    }
}
