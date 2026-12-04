//! Sign-in to an OAuth-protected MCP server, in two halves so an application can complete it in another
//! request with the same state store: `start_mcp_sign_in` refreshes the stored tokens when it can, or else
//! prepares the browser step and returns the authorization URL; `complete_mcp_sign_in` exchanges the
//! authorization code. The code arrives through a loopback callback server (`loopback.rs`), the
//! application's own https callback route, or a redirect URL the user pastes.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::abort::AbortSignal;
use crate::auth_provider::SharedFetch;
use crate::oauth::auth_provider::refresh_stored_tokens;
use crate::oauth::callback::OAuthCallback;
use crate::oauth::client_settings::{
    ClientRegistration, McpClientMetadataDocuments, McpOAuthClientOptions, McpOAuthServerStore,
    McpOAuthSettings, create_oauth_client_provider, offers_client_metadata_document,
    registered_redirect_urls, timed_fetch,
};
use crate::oauth::errors::OAuthFailure;
use crate::oauth::flow::{
    OAuthFlowOptions, OAuthFlowResult, authorize_mcp, step_up_scope, unique_scopes,
};
use crate::oauth::provider::McpOAuthState;
use crate::oauth::types::OAuthChallenge;
use crate::protocol::jsonrpc::McpFailure;

/// Options of both halves of a sign-in. Pass the same values to `start_mcp_sign_in` and `complete_mcp_sign_in`.
#[derive(Clone)]
pub struct McpSignInOptions {
    pub server_url: String,
    pub store: Arc<dyn McpOAuthServerStore>,
    pub settings: McpOAuthSettings,
    pub client_name: String,
    pub client_uri: Option<String>,
    pub client_metadata_documents: Option<Arc<dyn McpClientMetadataDocuments>>,
    /// How requests reach the network. Default: a new reqwest client.
    pub fetch: Option<SharedFetch>,
    /// Redirect URI chosen by the caller: a loopback one (`listen_for_loopback_sign_in`) or an https callback
    /// route of the application. Pass the same one to both halves: the authorization request may use a
    /// variant specific to the MCP server (`McpSignInRedirect::redirect_url`), which the flow derives from it.
    pub redirect_url: String,
    /// The server's challenge that asked for the sign-in; its resource metadata URL and scope apply.
    pub challenge: Option<OAuthChallenge>,
    /// Aborting stops the sign-in at once with `McpSignInCancelledError`, also while `start_mcp_sign_in` waits
    /// for the store's refresh lock. A refresh already sent still completes and saves its tokens.
    pub signal: Option<AbortSignal>,
}

impl McpSignInOptions {
    pub fn new(
        server_url: impl Into<String>,
        store: Arc<dyn McpOAuthServerStore>,
        redirect_url: impl Into<String>,
        client_name: impl Into<String>,
    ) -> Self {
        Self {
            server_url: server_url.into(),
            store,
            settings: McpOAuthSettings::default(),
            client_name: client_name.into(),
            client_uri: None,
            client_metadata_documents: None,
            fetch: None,
            redirect_url: redirect_url.into(),
            challenge: None,
            signal: None,
        }
    }

    pub fn client(&self) -> McpOAuthClientOptions {
        McpOAuthClientOptions {
            server_url: self.server_url.clone(),
            store: self.store.clone(),
            settings: self.settings.clone(),
            client_name: self.client_name.clone(),
            client_uri: self.client_uri.clone(),
            client_metadata_documents: self.client_metadata_documents.clone(),
            fetch: self.fetch.clone(),
        }
    }
}

/// The browser step of a sign-in, from `start_mcp_sign_in`. Plain data, so an application can persist it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSignInRedirect {
    /// Open in the user's browser.
    pub authorization_url: String,
    /// The redirect URI of the authorization request; the authorization response must arrive on it.
    pub redirect_url: String,
    /// The `state` parameter the authorization response must carry.
    pub state: String,
    /// The scope requested, if any. Saved with the tokens when the token response names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// Result of `start_mcp_sign_in`: signed in by refreshing the stored tokens, or the browser step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpSignInStart {
    Authorized,
    Redirect(McpSignInRedirect),
}

/// An authorization response: from a callback server, a callback route, or `response_from_redirect_url`.
pub type McpAuthorizationResponse = OAuthCallback;

/// First half of a sign-in. Without a step-up (`insufficient_scope`), it first tries to refresh the stored
/// tokens with the stored client, whatever `redirect_url` is (`Authorized`). The refresh takes the store's
/// refresh lock, so never call this while holding it; when another process holds the lock for the whole
/// wait (`McpRefreshLockBusyError`), the refresh is skipped, and any other failure of the lock fails the
/// sign-in. Otherwise it prepares the browser step (`Redirect`): a fresh `state`, and a stored client that
/// cannot use `redirect_url` is dropped with its tokens. Requests to the authorization server are
/// time-limited.
pub async fn start_mcp_sign_in(options: &McpSignInOptions) -> Result<McpSignInStart, McpFailure> {
    if options.signal.as_ref().is_some_and(AbortSignal::is_aborted) {
        return Err(OAuthFailure::SignInCancelled.into());
    }
    let step_up = options
        .challenge
        .as_ref()
        .is_some_and(|challenge| challenge.error.as_deref() == Some("insufficient_scope"));
    if !step_up && refresh_before_sign_in(options).await? == OAuthFlowResult::Authorized {
        return Ok(McpSignInStart::Authorized);
    }
    cancellable(
        options.signal.as_ref(),
        start_browser_step(options, step_up),
    )
    .await
    .map(McpSignInStart::Redirect)
}

/// Refresh the stored tokens, unless `cimd` is to replace a registered client. The refresh uses
/// `redirect_url` when the tokens came from a Client ID Metadata Document whose documents list it.
async fn refresh_before_sign_in(options: &McpSignInOptions) -> Result<OAuthFlowResult, McpFailure> {
    let store = options.store.clone();
    let task_options = options.clone();
    let refreshed = tokio::spawn(async move {
        let task_store = task_options.store.clone();
        store
            .with_refresh_lock(Box::pin(async move {
                if task_options
                    .signal
                    .as_ref()
                    .is_some_and(AbortSignal::is_aborted)
                {
                    return Ok(OAuthFlowResult::Redirect);
                }
                let Some(state) = task_store.load().await? else {
                    return Ok(OAuthFlowResult::Redirect);
                };
                if state
                    .tokens
                    .as_ref()
                    .is_none_or(|tokens| tokens.refresh_token.is_none())
                {
                    return Ok(OAuthFlowResult::Redirect);
                }
                if task_options.settings.client_registration == Some(ClientRegistration::Cimd)
                    && state.client_information.is_some()
                    && task_options
                        .settings
                        .client_id
                        .as_deref()
                        .is_none_or(str::is_empty)
                {
                    return Ok(OAuthFlowResult::Redirect);
                }
                refresh_stored_tokens(
                    &task_options.client(),
                    &state,
                    &crate::oauth::auth_provider::RefreshOptions {
                        fetch: None,
                        challenge: task_options.challenge.clone(),
                        redirect_url: Some(task_options.redirect_url.clone()),
                    },
                )
                .await
            }))
            .await
    });
    let outcome = match &options.signal {
        Some(signal) => tokio::select! {
            () = signal.cancelled() => return Err(OAuthFailure::SignInCancelled.into()),
            joined = refreshed => joined,
        },
        None => refreshed.await,
    };
    match outcome {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(error)) if matches!(error.as_oauth(), Some(OAuthFailure::RefreshLockBusy)) => {
            Ok(OAuthFlowResult::Redirect)
        }
        Ok(Err(error)) => Err(error),
        Err(error) => Err(McpFailure::other(error.to_string())),
    }
}

async fn start_browser_step(
    options: &McpSignInOptions,
    step_up: bool,
) -> Result<McpSignInRedirect, McpFailure> {
    let stored = options.store.load().await?;
    if let Some(stored) = &stored {
        options
            .store
            .save(state_for_sign_in(stored.clone(), options))
            .await?;
    }
    let authorization_url: Arc<Mutex<Option<Url>>> = Arc::default();
    let captured = authorization_url.clone();
    let provider = create_oauth_client_provider(
        &options.client(),
        &options.redirect_url,
        Arc::new(move |url| {
            *captured.lock().unwrap_or_else(PoisonError::into_inner) = Some(url);
            Box::pin(async { Ok(()) })
        }),
    )?;
    let challenge_scope = options
        .challenge
        .as_ref()
        .and_then(|challenge| challenge.scope.as_deref());
    let extra = if step_up {
        step_up_scope(
            stored
                .as_ref()
                .and_then(|state| state.tokens.as_ref())
                .and_then(|tokens| tokens.scope.as_deref()),
            challenge_scope,
        )
    } else {
        challenge_scope.map(str::to_owned)
    };
    let scope = unique_scopes(&[options.settings.scope.as_deref(), extra.as_deref()]);
    let mut flow = flow_options(options)?;
    flow.scope = scope;
    flow.skip_refresh = true;
    authorize_mcp(&provider, &flow).await?;
    let url = authorization_url
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or_else(|| McpFailure::other("OAuth flow did not produce an authorization URL"))?;
    let query = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let requested_scope = query("scope").filter(|scope| !scope.is_empty());
    Ok(McpSignInRedirect {
        authorization_url: url.to_string(),
        redirect_url: query("redirect_uri").unwrap_or_else(|| options.redirect_url.clone()),
        state: provider.oauth_state().await?,
        scope: requested_scope,
    })
}

/// The stored state for a browser step: without the last sign-in's `state`, and without a client that
/// cannot use `redirect_url`, along with its tokens.
fn state_for_sign_in(stored: McpOAuthState, options: &McpSignInOptions) -> McpOAuthState {
    let settings = &options.settings;
    let mut next = stored.clone();
    next.oauth_state = None;
    let keep_client = settings
        .client_id
        .as_deref()
        .is_some_and(|id| !id.is_empty())
        || if stored.client_information.is_some() {
            settings.client_registration != Some(ClientRegistration::Cimd)
                && registered_redirect_urls(stored.client_information.as_ref())
                    .contains(&options.redirect_url)
        } else {
            offers_client_metadata_document(
                settings,
                options.client_metadata_documents.as_deref(),
                &options.redirect_url,
            )
        };
    if !keep_client {
        next.client_information = None;
        next.tokens = None;
        next.tokens_expire_at = None;
    }
    next
}

/// Second half of a sign-in: exchanges the authorization code of `response` and saves the tokens. Pass
/// the options given to `start_mcp_sign_in`, including its `redirect_url` (not `authorization.redirect_url`).
/// Fails when the response carries another `state`, when another sign-in started with the store since, or
/// when the exchange would use another redirect URI than the authorization request (the options changed).
/// A redirect URL the user pasted goes through `response_from_redirect_url` first, which checks its path.
pub async fn complete_mcp_sign_in(
    options: &McpSignInOptions,
    authorization: &McpSignInRedirect,
    response: &McpAuthorizationResponse,
) -> Result<(), McpFailure> {
    cancellable(options.signal.as_ref(), async {
        if response.state != authorization.state {
            return Err(McpFailure::other(
                "The authorization response belongs to a different sign-in",
            ));
        }
        let current = options
            .store
            .load()
            .await?
            .and_then(|state| state.oauth_state);
        if current.as_deref() != Some(authorization.state.as_str()) {
            return Err(McpFailure::other(
                "Another sign-in to this MCP server started since; sign in again",
            ));
        }
        let provider = create_oauth_client_provider(
            &options.client(),
            &options.redirect_url,
            crate::oauth::client_settings::ignore_redirect(),
        )?;
        let mut flow = flow_options(options)?;
        flow.scope.clone_from(&authorization.scope);
        flow.authorization_redirect_url = Some(authorization.redirect_url.clone());
        flow.authorization_code = Some(response.code.clone());
        flow.iss.clone_from(&response.iss);
        authorize_mcp(&provider, &flow).await?;
        Ok(())
    })
    .await
}

/// `authorize_mcp` options of a sign-in, without the scope.
fn flow_options(options: &McpSignInOptions) -> Result<OAuthFlowOptions, McpFailure> {
    Ok(OAuthFlowOptions {
        server_url: options.server_url.clone(),
        fetch: Some(timed_fetch(options.fetch.clone())?),
        signal: options.signal.clone(),
        resource_metadata_url: options
            .challenge
            .as_ref()
            .and_then(|challenge| challenge.resource_metadata_url.clone()),
        authorization_server_metadata_url: options.settings.auth_server_metadata_url.clone(),
        ..OAuthFlowOptions::default()
    })
}

/// Run `task`, reporting an abort of `signal` as `McpSignInCancelledError`.
pub async fn cancellable<T>(
    signal: Option<&AbortSignal>,
    task: impl Future<Output = Result<T, McpFailure>>,
) -> Result<T, McpFailure> {
    if signal.is_some_and(AbortSignal::is_aborted) {
        return Err(OAuthFailure::SignInCancelled.into());
    }
    match task.await {
        Err(_) if signal.is_some_and(AbortSignal::is_aborted) => {
            Err(OAuthFailure::SignInCancelled.into())
        }
        other => other,
    }
}
