use std::{error::Error, fmt, sync::Arc};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::types::{ProviderEnv, ProviderHeaders, RequestAuthErrorKind};

#[derive(Default, PartialEq, Eq)]
pub struct ModelAuth {
    pub api_key: Option<String>,
    pub headers: ProviderHeaders,
    pub base_url: Option<String>,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ApiKeyCredential {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<ProviderEnv>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct OAuthCredential {
    pub refresh: String,
    pub access: String,
    pub expires: f64,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Credential {
    ApiKey(ApiKeyCredential),
    #[serde(rename = "oauth")]
    OAuth(OAuthCredential),
}

impl Credential {
    pub fn auth_type(&self) -> AuthType {
        match self {
            Self::ApiKey(_) => AuthType::ApiKey,
            Self::OAuth(_) => AuthType::OAuth,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthType {
    ApiKey,
    #[serde(rename = "oauth")]
    OAuth,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CredentialInfo {
    pub provider_id: String,
    pub auth_type: AuthType,
}

#[derive(Default)]
pub struct AuthOperationOptions {
    pub signal: Option<CancellationToken>,
}

impl AuthOperationOptions {
    pub(crate) fn check(&self) -> AuthResultValue<()> {
        match &self.signal {
            Some(signal) => check_cancelled(signal),
            None => Ok(()),
        }
    }
}

pub type CredentialUpdate = Box<
    dyn FnOnce(Option<Credential>) -> BoxFuture<'static, AuthResultValue<Option<Credential>>>
        + Send,
>;

pub trait CredentialStore: Send + Sync {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>>;
    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>>;
    fn modify<'a>(
        &'a self,
        provider_id: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>>;
    fn delete<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()>;
}

pub trait AuthContext: Send + Sync {
    fn env(&self, _name: &str) -> Option<String> {
        None
    }

    fn raw_env(&self, name: &str) -> Option<String> {
        self.env(name)
    }

    fn file_exists(&self, _path: &str) -> bool {
        false
    }

    fn http_config(&self) -> Result<crate::utils::http::HttpConfig, crate::types::StreamError> {
        crate::utils::http::resolve_http_config_loading_ca(None, None, &|name| self.raw_env(name))
    }
}

pub struct AuthResult {
    pub auth: ModelAuth,
    pub env: Option<ProviderEnv>,
    pub session_env: Option<ProviderEnv>,
    pub source: Option<String>,
}

pub struct AuthCheck {
    pub source: Option<String>,
    pub auth_type: AuthType,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AuthPromptOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthPrompt {
    Text {
        message: String,
        placeholder: Option<String>,
    },
    Secret {
        message: String,
        placeholder: Option<String>,
    },
    Select {
        message: String,
        options: Vec<AuthPromptOption>,
    },
    ManualCode {
        message: String,
        placeholder: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct AuthInfoLink {
    pub url: String,
    pub label: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum AuthEvent {
    Info {
        message: String,
        links: Vec<AuthInfoLink>,
    },
    AuthUrl {
        url: String,
        instructions: Option<String>,
    },
    DeviceCode {
        user_code: String,
        verification_uri: String,
        open_browser_on_confirm: Option<bool>,
        copy_code_on_confirm: Option<bool>,
        interval_seconds: Option<f64>,
        expires_in_seconds: Option<u64>,
    },
    Progress {
        message: String,
    },
}

pub trait AuthInteraction: Send + Sync {
    fn prompt(&self, prompt: AuthPrompt, signal: CancellationToken) -> AuthFuture<'_, String>;
    fn notify(&self, event: AuthEvent);
}

pub trait ApiKeyAuth: Send + Sync {
    fn name(&self) -> &str;

    /// Whether `login` asks for a credential. Providers resolved only from the
    /// environment (AWS profiles, ambient files) leave it `false`.
    fn has_login(&self) -> bool {
        false
    }

    fn login<'a>(
        &'a self,
        _interaction: &'a dyn AuthInteraction,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async {
            Err(AuthError::new(
                AuthErrorKind::Auth,
                "API key login is not supported",
            ))
        })
    }

    fn check<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthCheck>> {
        Box::pin(async move {
            Ok(self
                .resolve(ctx, credential, signal)
                .await?
                .map(|result| AuthCheck {
                    source: result.source,
                    auth_type: AuthType::ApiKey,
                }))
        })
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>>;
}

#[derive(Default)]
pub struct LoginOptions<'a> {
    pub get_device_id: Option<&'a (dyn Fn() -> String + Send + Sync)>,
    pub agent_name: Option<&'a str>,
}

pub trait OAuthAuth: Send + Sync {
    fn name(&self) -> &str;
    fn is_subscription(&self) -> bool {
        false
    }
    fn login_label(&self) -> Option<&str> {
        None
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential>;
    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential>;
    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth>;
}

#[derive(Clone, Default)]
pub struct ProviderAuth {
    pub api_key: Option<Arc<dyn ApiKeyAuth>>,
    pub oauth: Option<Arc<dyn OAuthAuth>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthErrorKind {
    Auth,
    Request(RequestAuthErrorKind),
    OAuth,
    Cancelled,
    Io,
    Provider,
    Stream,
    ModelSource,
    Timeout,
}

#[derive(Clone, Debug)]
pub struct AuthError {
    pub kind: AuthErrorKind,
    pub message: String,
    cause: Option<Arc<dyn Error + Send + Sync>>,
}

impl AuthError {
    pub fn new(kind: AuthErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            cause: None,
        }
    }

    pub fn for_request(kind: RequestAuthErrorKind, provider: &str) -> Self {
        let message = match kind {
            RequestAuthErrorKind::MissingResolvedKey => {
                "authHeader requires a resolved API key".to_owned()
            }
            RequestAuthErrorKind::ProviderNotConfigured => {
                format!("Provider is not configured: {provider}")
            }
            RequestAuthErrorKind::UnknownProvider => format!("Unknown provider: {provider}"),
        };
        Self::new(AuthErrorKind::Request(kind), message)
    }

    pub fn with_cause(
        kind: AuthErrorKind,
        message: impl Into<String>,
        cause: impl Error + Send + Sync + 'static,
    ) -> Self {
        let message =
            crate::utils::models_error::with_cause_detail(message.into(), Some(&cause.to_string()));
        Self::with_included_cause(kind, message, cause)
    }

    pub(crate) fn from_cause(
        kind: AuthErrorKind,
        cause: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self::with_included_cause(kind, cause.to_string(), cause)
    }

    pub(crate) fn with_included_cause(
        kind: AuthErrorKind,
        message: String,
        cause: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            kind,
            message,
            cause: Some(Arc::new(cause)),
        }
    }

    pub(crate) fn oauth(message: impl Into<String>) -> Self {
        Self::new(AuthErrorKind::OAuth, message)
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(AuthErrorKind::Cancelled, "Login cancelled")
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for AuthError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause.as_deref().map(|cause| cause as &dyn Error)
    }
}

impl From<std::io::Error> for AuthError {
    fn from(error: std::io::Error) -> Self {
        Self::from_cause(AuthErrorKind::Io, error)
    }
}

pub type AuthResultValue<T> = Result<T, AuthError>;
pub type AuthFuture<'a, T> = BoxFuture<'a, AuthResultValue<T>>;

pub(crate) fn check_cancelled(signal: &CancellationToken) -> AuthResultValue<()> {
    if signal.is_cancelled() {
        Err(AuthError::cancelled())
    } else {
        Ok(())
    }
}
