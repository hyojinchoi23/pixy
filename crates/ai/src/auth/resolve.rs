use std::{sync::Arc, time::Duration};

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::{types::ProviderEnv, utils::event_stream::now_ms};

use super::{
    context::OverlayAuthContext,
    helpers::cancelable,
    types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthError, AuthErrorKind, AuthOperationOptions,
        AuthResult, AuthResultValue, Credential, CredentialStore, OAuthAuth, OAuthCredential,
        ProviderAuth, check_cancelled,
    },
};

const DEFAULT_OAUTH_MINIMUM_VALIDITY_MS: u64 = 5 * 60 * 1000;
const OAUTH_REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct AuthResolutionOverrides<'a> {
    pub api_key: Option<&'a str>,
    pub env: Option<&'a ProviderEnv>,
    pub min_oauth_validity_ms: Option<u64>,
    pub signal: Option<&'a CancellationToken>,
}

pub async fn resolve_provider_auth(
    provider_id: &str,
    provider: &ProviderAuth,
    credentials: Arc<dyn CredentialStore>,
    context: &dyn AuthContext,
    overrides: AuthResolutionOverrides<'_>,
) -> AuthResultValue<Option<AuthResult>> {
    let default_signal = CancellationToken::new();
    let signal = overrides.signal.unwrap_or(&default_signal);
    let context = OverlayAuthContext {
        base: context,
        env: overrides.env,
    };
    cancelable(signal, async {
        if let (Some(key), Some(api_key)) = (overrides.api_key, provider.api_key.as_deref()) {
            let credential = ApiKeyCredential {
                key: Some(key.into()),
                env: overrides.env.cloned(),
            };
            return resolve_api_key(provider_id, api_key, &context, Some(&credential), signal)
                .await;
        }

        let stored = credentials
            .read(
                provider_id,
                AuthOperationOptions {
                    signal: Some(signal.clone()),
                },
            )
            .await
            .map_err(|error| {
                AuthError::with_cause(
                    AuthErrorKind::Auth,
                    format!("Credential store read failed for {provider_id}"),
                    error,
                )
            })?;
        match stored {
            Some(Credential::OAuth(stored)) => {
                let Some(oauth) = &provider.oauth else {
                    return Ok(None);
                };
                resolve_stored_oauth(
                    credentials,
                    provider_id,
                    oauth.clone(),
                    stored,
                    signal,
                    overrides.min_oauth_validity_ms,
                )
                .await
            }
            Some(Credential::ApiKey(mut stored)) => {
                let Some(api_key) = provider.api_key.as_deref() else {
                    return Ok(None);
                };
                if let Some(env) = overrides.env {
                    stored
                        .env
                        .get_or_insert_with(ProviderEnv::new)
                        .extend(env.clone());
                }
                resolve_api_key(provider_id, api_key, &context, Some(&stored), signal).await
            }
            None => match provider.api_key.as_deref() {
                Some(api_key) => {
                    resolve_api_key(provider_id, api_key, &context, None, signal).await
                }
                None => Ok(None),
            },
        }
    })
    .await
}

async fn resolve_api_key(
    provider_id: &str,
    api_key: &dyn ApiKeyAuth,
    context: &dyn AuthContext,
    credential: Option<&ApiKeyCredential>,
    signal: &CancellationToken,
) -> AuthResultValue<Option<AuthResult>> {
    api_key
        .resolve(context, credential, signal)
        .await
        .map_err(|error| {
            AuthError::with_cause(
                AuthErrorKind::Auth,
                format!("API key auth failed for provider {provider_id}"),
                error,
            )
        })
}

pub async fn refresh_stored_oauth_credential(
    credentials: Arc<dyn CredentialStore>,
    provider_id: &str,
    oauth: Arc<dyn OAuthAuth>,
    needs_refresh: impl Fn(&OAuthCredential) -> bool + Send + 'static,
    signal: &CancellationToken,
) -> AuthResultValue<Option<OAuthCredential>> {
    check_cancelled(signal)?;
    let provider_id = provider_id.to_owned();
    let signal = signal.clone();
    tokio::spawn(async move {
        let (start, started) = oneshot::channel::<oneshot::Sender<()>>();
        let lock_wait = CancellationToken::new();
        let work = credentials.modify(
            &provider_id,
            Box::new({
                let signal = signal.clone();
                let provider_id = provider_id.clone();
                move |current| {
                    Box::pin(async move {
                        check_cancelled(&signal)?;
                        let (proceed, ready) = oneshot::channel();
                        start.send(proceed).map_err(|_| AuthError::cancelled())?;
                        ready.await.map_err(|_| AuthError::cancelled())?;
                        let Some(Credential::OAuth(current)) = current else {
                            return Ok(None);
                        };
                        if !needs_refresh(&current) {
                            return Ok(None);
                        }

                        let refresh_signal = CancellationToken::new();
                        let refreshed = tokio::time::timeout(
                            OAUTH_REFRESH_TIMEOUT,
                            oauth.refresh(&current, &refresh_signal),
                        )
                        .await
                        .unwrap_or_else(|_| {
                            refresh_signal.cancel();
                            Err(AuthError::oauth("OAuth refresh timed out"))
                        })
                        .map_err(|error| {
                            AuthError::with_cause(
                                AuthErrorKind::OAuth,
                                format!("OAuth refresh failed for {provider_id}"),
                                error,
                            )
                        })?;
                        Ok(Some(Credential::OAuth(refreshed)))
                    })
                }
            }),
            AuthOperationOptions {
                signal: Some(lock_wait.clone()),
            },
        );
        tokio::pin!(work);
        let post = tokio::select! {
            biased;
            proceed = started => {
                if let Ok(proceed) = proceed {
                    let _ = proceed.send(());
                }
                work.await
            },
            post = &mut work => post,
            () = signal.cancelled() => {
                lock_wait.cancel();
                return Err(AuthError::cancelled());
            }
        }
        .map_err(|error| match error.kind {
            AuthErrorKind::OAuth | AuthErrorKind::Cancelled | AuthErrorKind::Timeout => error,
            _ => AuthError::with_cause(
                AuthErrorKind::Auth,
                format!("Credential store modify failed for {provider_id}"),
                error,
            ),
        })?;
        Ok(match post {
            Some(Credential::OAuth(credential)) => Some(credential),
            _ => None,
        })
    })
    .await
    .map_err(|error| {
        AuthError::with_cause(AuthErrorKind::Auth, "OAuth refresh task failed", error)
    })?
}

async fn resolve_stored_oauth(
    credentials: Arc<dyn CredentialStore>,
    provider_id: &str,
    oauth: Arc<dyn OAuthAuth>,
    stored: OAuthCredential,
    signal: &CancellationToken,
    min_validity_ms: Option<u64>,
) -> AuthResultValue<Option<AuthResult>> {
    let minimum = min_validity_ms
        .unwrap_or_default()
        .max(DEFAULT_OAUTH_MINIMUM_VALIDITY_MS) as f64;
    let expires_soon =
        move |credential: &OAuthCredential| now_ms() as f64 + minimum >= credential.expires;
    let credential = if expires_soon(&stored) {
        let post = refresh_stored_oauth_credential(
            credentials,
            provider_id,
            oauth.clone(),
            expires_soon,
            signal,
        )
        .await?;
        let Some(post) = post else { return Ok(None) };
        if min_validity_ms.is_some() && expires_soon(&post) {
            return Err(AuthError::oauth(format!(
                "OAuth refresh returned a token that expires too soon for {provider_id}"
            )));
        }
        post
    } else {
        stored
    };

    let auth = oauth.to_auth(&credential).await.map_err(|error| {
        AuthError::with_cause(
            AuthErrorKind::OAuth,
            format!("OAuth auth derivation failed for {provider_id}"),
            error,
        )
    })?;
    Ok(Some(AuthResult {
        session_env: None,
        auth,
        source: Some("OAuth".into()),
        env: None,
    }))
}
