//! The auth provider for connections to an OAuth-protected MCP server: it sends the stored access token
//! and refreshes it, but never starts a browser flow. When the user has to sign in, it fails with
//! `McpOAuthAuthorizationRequiredError` and the application runs `start_mcp_sign_in`.

use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use url::Url;

use crate::auth_provider::{AuthProvider, SharedFetch, UnauthorizedContext};
use crate::oauth::client_settings::{
    DEFAULT_REDIRECT_URL, McpClientMetadataDocuments, McpOAuthClientOptions, McpOAuthServerStore,
    McpOAuthSettings, create_oauth_client_provider, ignore_redirect, loopback_settings,
    registered_redirect_urls, timed_fetch,
};
use crate::oauth::discovery::parse_www_authenticate;
use crate::oauth::errors::OAuthFailure;
use crate::oauth::flow::{OAuthFlowOptions, OAuthFlowResult, authorize_mcp};
use crate::oauth::provider::{McpOAuthState, now_ms};
use crate::oauth::types::OAuthChallenge;
use crate::protocol::jsonrpc::McpFailure;

/// Access tokens this close to expiry are refreshed before they are sent.
const REFRESH_SKEW_MS: f64 = 30_000.0;

type Refreshing = Shared<BoxFuture<'static, Result<(), McpFailure>>>;

pub struct McpAuthProviderOptions {
    pub server_url: String,
    pub store: Arc<dyn McpOAuthServerStore>,
    /// `client_name` for dynamic client registration unless the settings name another: the application.
    pub client_name: String,
    pub client_uri: Option<String>,
    pub client_metadata_documents: Option<Arc<dyn McpClientMetadataDocuments>>,
    /// How requests reach the network. Default: a new reqwest client.
    pub fetch: Option<SharedFetch>,
    /// Only called when a refresh is needed, so a secret that fails to resolve fails the refresh instead of
    /// the whole connection setup.
    pub settings: Arc<dyn Fn() -> Result<McpOAuthSettings, McpFailure> + Send + Sync>,
    /// Receives the server's `WWW-Authenticate` challenge so sign-in can use its resource metadata URL and scope.
    pub on_challenge: Arc<dyn Fn(OAuthChallenge) + Send + Sync>,
    /// A redirect URI the application signs in with, such as its https callback route. Refreshing tokens
    /// from a sign-in with a Client ID Metadata Document needs a redirect URI the documents list; a
    /// refresh never redirects, so any listed one works. Default: the loopback redirect URI of `settings`.
    pub redirect_url: Option<String>,
}

struct Core {
    options: McpAuthProviderOptions,
    refreshing: Mutex<Option<Refreshing>>,
}

/// An `AuthProvider` that can say when its refreshes have finished.
pub struct McpAuthProvider {
    core: Arc<Core>,
}

/// Auth provider for MCP connections: sends the stored access token and refreshes it when it is about
/// to expire or after a 401. Fails with `McpOAuthAuthorizationRequiredError` when the user has to sign in,
/// including when the server asks for more scope (`insufficient_scope`).
///
/// Many servers rotate refresh tokens, so two refreshes with the same refresh token lose the grant.
/// Requests in this process share one refresh, and other processes are kept out by the store's
/// refresh lock, held from reading the tokens to saving new ones. Tokens that changed meanwhile
/// (another process refreshed them, or the user signed in) are used without refreshing.
pub fn create_mcp_auth_provider(options: McpAuthProviderOptions) -> Arc<McpAuthProvider> {
    Arc::new(McpAuthProvider {
        core: Arc::new(Core {
            options,
            refreshing: Mutex::new(None),
        }),
    })
}

impl McpAuthProvider {
    /// Resolves when no refresh is running, so shutdown does not drop rotated tokens before they are saved.
    pub async fn settled(&self) {
        let running = self
            .core
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(running) = running {
            let _ = running.await;
        }
    }

    /// Replace `stale_token`, the access token that expired or was rejected.
    fn refresh(
        &self,
        stale_token: Option<String>,
        fetch: Option<SharedFetch>,
        challenge: Option<OAuthChallenge>,
    ) -> Refreshing {
        let mut slot = self
            .core
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = slot.as_ref() {
            return running.clone();
        }
        let provider = self.core.clone();
        let task: BoxFuture<'static, Result<(), McpFailure>> = Box::pin(async move {
            let options = &provider.options;
            let task_provider = provider.clone();
            let result = options
                .store
                .with_refresh_lock(Box::pin(async move {
                    let options = &task_provider.options;
                    let state = options.store.load().await?;
                    if state
                        .as_ref()
                        .and_then(|state| state.tokens.as_ref())
                        .map(|tokens| tokens.access_token.as_str())
                        != stale_token.as_deref()
                    {
                        return Ok(OAuthFlowResult::Authorized);
                    }
                    let Some(state) = state.filter(|state| {
                        state
                            .tokens
                            .as_ref()
                            .is_some_and(|tokens| tokens.refresh_token.is_some())
                    }) else {
                        return Err(OAuthFailure::AuthorizationRequired.into());
                    };
                    let client = McpOAuthClientOptions {
                        server_url: options.server_url.clone(),
                        store: options.store.clone(),
                        settings: (options.settings)()?,
                        client_name: options.client_name.clone(),
                        client_uri: options.client_uri.clone(),
                        client_metadata_documents: options.client_metadata_documents.clone(),
                        fetch: options.fetch.clone(),
                    };
                    let result = refresh_stored_tokens(
                        &client,
                        &state,
                        &RefreshOptions {
                            fetch,
                            challenge,
                            redirect_url: options.redirect_url.clone(),
                        },
                    )
                    .await?;
                    if result == OAuthFlowResult::Redirect {
                        return Err(OAuthFailure::AuthorizationRequired.into());
                    }
                    Ok(OAuthFlowResult::Authorized)
                }))
                .await
                .map(|_| ());
            *provider
                .refreshing
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            result
        });
        let shared = task.shared();
        *slot = Some(shared.clone());
        shared
    }
}

impl AuthProvider for McpAuthProvider {
    fn token(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            let running = self
                .core
                .refreshing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(running) = running {
                let _ = running.await;
            }
            let state = self.core.options.store.load().await.ok().flatten()?;
            let token = state
                .tokens
                .as_ref()
                .map(|tokens| tokens.access_token.clone());
            let expired = state
                .tokens_expire_at
                .is_some_and(|expires_at| expires_at - REFRESH_SKEW_MS <= now_ms());
            let refreshable = state
                .tokens
                .as_ref()
                .is_some_and(|tokens| tokens.refresh_token.is_some());
            if !expired || !refreshable {
                return token;
            }
            let _ = self.refresh(token, None, None).await;
            self.core
                .options
                .store
                .load()
                .await
                .ok()
                .flatten()?
                .tokens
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
            (self.core.options.on_challenge)(challenge.clone());
            if challenge.error.as_deref() == Some("insufficient_scope") {
                return Err(OAuthFailure::AuthorizationRequired.into());
            }
            self.refresh(context.token, Some(context.fetch), Some(challenge))
                .await
        })
    }
}

#[derive(Clone, Default)]
pub struct RefreshOptions {
    /// Default: the client's fetch.
    pub fetch: Option<SharedFetch>,
    pub challenge: Option<OAuthChallenge>,
    pub redirect_url: Option<String>,
}

/// Refresh the tokens of `state` with the stored client (or the document it signed in with), or report
/// `Redirect` when that is not possible. `options.redirect_url` is a redirect URI the application signs in
/// with, tried before the loopback ones of the settings and the stored client. Never registers a client or
/// prepares an authorization request, so a pending sign-in stays usable. Call while holding the store's
/// refresh lock. Not cancellable: a refresh the server answered may have rotated the refresh token, so its
/// answer must be saved.
pub async fn refresh_stored_tokens(
    client: &McpOAuthClientOptions,
    state: &McpOAuthState,
    options: &RefreshOptions,
) -> Result<OAuthFlowResult, McpFailure> {
    let candidates: Vec<String> = [
        options.redirect_url.clone(),
        loopback_settings(&client.settings)?.fixed_redirect_url,
        registered_redirect_urls(state.client_information.as_ref())
            .into_iter()
            .next(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let redirect_url = candidates
        .into_iter()
        .find(|url| {
            client
                .client_metadata_documents
                .as_ref()
                .is_some_and(|documents| documents.lists_redirect_url(url))
        })
        .unwrap_or_else(|| DEFAULT_REDIRECT_URL.to_owned());
    let provider = create_oauth_client_provider(client, &redirect_url, ignore_redirect())?;
    authorize_mcp(
        &provider,
        &OAuthFlowOptions {
            server_url: client.server_url.clone(),
            resource_metadata_url: options
                .challenge
                .as_ref()
                .and_then(|challenge| challenge.resource_metadata_url.clone()),
            authorization_server_metadata_url: client
                .settings
                .auth_server_metadata_url
                .clone()
                .map(|url: Url| url),
            fetch: Some(timed_fetch(
                options.fetch.clone().or_else(|| client.fetch.clone()),
            )?),
            refresh_only: true,
            ..OAuthFlowOptions::default()
        },
    )
    .await
}
