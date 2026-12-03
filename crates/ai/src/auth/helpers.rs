use crate::types::{Model, StreamError, StreamOptions};

use std::sync::Arc;

use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use super::types::{
    ApiKeyAuth, ApiKeyCredential, AuthContext, AuthError, AuthFuture, AuthInteraction, AuthPrompt,
    AuthResult, AuthResultValue, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
    check_cancelled,
};

pub fn env_api_key_auth(
    name: impl Into<String>,
    env_vars: &'static [&'static str],
) -> impl ApiKeyAuth {
    EnvApiKeyAuth {
        name: name.into(),
        env_vars,
    }
}

struct EnvApiKeyAuth {
    name: String,
    env_vars: &'static [&'static str],
}

impl ApiKeyAuth for EnvApiKeyAuth {
    fn name(&self) -> &str {
        &self.name
    }

    fn has_login(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async move {
            let key = cancelable(
                signal,
                interaction.prompt(
                    AuthPrompt::Secret {
                        message: format!("Enter {}", self.name),
                        placeholder: None,
                    },
                    signal.clone(),
                ),
            )
            .await?;
            Ok(ApiKeyCredential {
                key: Some(key),
                env: None,
            })
        })
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            check_cancelled(signal)?;
            if let Some(credential) = credential
                && let Some(key) = credential.key.as_ref().filter(|key| !key.is_empty())
            {
                return Ok(Some(AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some(key.clone()),
                        ..Default::default()
                    },
                    env: credential.env.clone(),
                    source: Some("stored credential".into()),
                }));
            }
            for &name in self.env_vars {
                let value = ctx.env(name);
                check_cancelled(signal)?;
                if let Some(key) = value.filter(|key| !key.is_empty()) {
                    return Ok(Some(AuthResult {
                        session_env: None,
                        auth: ModelAuth {
                            api_key: Some(key),
                            ..Default::default()
                        },
                        env: None,
                        source: Some(name.into()),
                    }));
                }
            }
            Ok(None)
        })
    }
}

type OAuthLoader = dyn Fn() -> AuthFuture<'static, Arc<dyn OAuthAuth>> + Send + Sync;

pub struct LazyOAuth {
    pub name: String,
    pub is_subscription: bool,
    pub login_label: Option<String>,
    load: Box<OAuthLoader>,
    loaded: OnceCell<AuthResultValue<Arc<dyn OAuthAuth>>>,
}

impl LazyOAuth {
    pub fn new(
        name: impl Into<String>,
        is_subscription: bool,
        login_label: Option<String>,
        load: impl Fn() -> AuthFuture<'static, Arc<dyn OAuthAuth>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            is_subscription,
            login_label,
            load: Box::new(load),
            loaded: OnceCell::new(),
        }
    }

    async fn loaded(&self) -> AuthResultValue<&dyn OAuthAuth> {
        self.loaded
            .get_or_init(|| (self.load)())
            .await
            .as_deref()
            .map_err(Clone::clone)
    }
}

impl OAuthAuth for LazyOAuth {
    fn name(&self) -> &str {
        &self.name
    }
    fn is_subscription(&self) -> bool {
        self.is_subscription
    }
    fn login_label(&self) -> Option<&str> {
        self.login_label.as_deref()
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            self.loaded()
                .await?
                .login(interaction, options, signal)
                .await
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move { self.loaded().await?.refresh(credential, signal).await })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move { self.loaded().await?.to_auth(credential).await })
    }
}

pub(crate) async fn cancelable<T>(
    signal: &CancellationToken,
    operation: impl Future<Output = AuthResultValue<T>>,
) -> AuthResultValue<T> {
    tokio::select! {
        biased;
        () = signal.cancelled() => Err(AuthError::cancelled()),
        result = operation => result,
    }
}

pub(crate) fn get_client_api_key<'a>(
    model: &Model,
    options: &'a StreamOptions,
) -> Result<&'a str, StreamError> {
    if let Some(key) = options.api_key.as_deref().filter(|key| !key.is_empty()) {
        return Ok(key);
    }
    for (name, value) in &options.headers {
        if (name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("cf-aig-authorization"))
            && value
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
        {
            return Ok("unused");
        }
    }
    Err(missing_api_key(model))
}

pub(crate) fn require_api_key<'a>(
    model: &Model,
    options: &'a StreamOptions,
) -> Result<&'a str, StreamError> {
    options
        .api_key
        .as_deref()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| missing_api_key(model))
}

fn missing_api_key(model: &Model) -> StreamError {
    StreamError::new(format!("No API key for provider: {}", model.provider))
}
