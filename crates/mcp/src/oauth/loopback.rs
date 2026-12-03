//! How the authorization response of a sign-in reaches a local application: a loopback callback server
//! the browser redirects to, or a redirect URL the user pastes from the browser address bar.

use std::sync::Arc;

use futures::future::BoxFuture;
use url::Url;

use crate::abort::{AbortController, AbortSignal};
use crate::oauth::callback::{OAuthCallbackServer, OAuthCallbackServerOptions, RenderPage};
use crate::oauth::client_settings::{
    McpClientMetadataDocuments, McpOAuthSettings, loopback_settings,
    offers_client_metadata_document, registered_redirect_urls, server_specific_path,
};
use crate::oauth::errors::OAuthFailure;
use crate::oauth::provider::McpOAuthStateStore;
use crate::oauth::sign_in::{McpAuthorizationResponse, McpSignInRedirect, cancellable};
use crate::protocol::jsonrpc::McpFailure;

/// A loopback callback server and the redirect URI it serves.
pub struct McpLoopbackCallback {
    pub callback: OAuthCallbackServer,
    /// Pass to `start_mcp_sign_in` and `complete_mcp_sign_in`.
    pub redirect_url: String,
}

pub struct LoopbackSignInListenOptions {
    pub server_url: String,
    pub store: Arc<dyn McpOAuthStateStore>,
    pub settings: McpOAuthSettings,
    pub client_metadata_documents: Option<Arc<dyn McpClientMetadataDocuments>>,
    /// Renders the browser page after the redirect. Default: plain text.
    pub render_page: Option<RenderPage>,
}

/// Listen for the authorization response of a sign-in on loopback, where `settings` say: `callback_url`
/// and `callback_port`, else the port of the stored client's redirect URI (so that client stays valid) or
/// a free one. Pass the sign-in's `client_metadata_documents`, so the callback server also serves the
/// server-specific redirect URI. Close the callback server when the sign-in ends.
pub async fn listen_for_loopback_sign_in(
    options: LoopbackSignInListenOptions,
) -> Result<McpLoopbackCallback, McpFailure> {
    let settings = &options.settings;
    let loopback = loopback_settings(settings)?;
    let state = options.store.load().await?;
    let registered = registered_redirect_urls(
        state
            .as_ref()
            .and_then(|state| state.client_information.as_ref()),
    )
    .into_iter()
    .next();
    let port = loopback.port.or_else(|| {
        registered
            .as_deref()
            .and_then(|url| Url::parse(url).ok())
            .and_then(|url| url.port())
    });
    let offers_document = offers_client_metadata_document(
        settings,
        options.client_metadata_documents.as_deref(),
        &loopback.url,
    );
    let listen_options = OAuthCallbackServerOptions {
        host: Some(loopback.host.clone()),
        redirect_host: Some(loopback.redirect_host.clone()),
        path: Some(loopback.path.clone()),
        extra_paths: if offers_document {
            vec![server_specific_path(&loopback.path, &options.server_url)?]
        } else {
            Vec::new()
        },
        render_page: options.render_page.clone(),
        port: None,
        timeout: None,
    };
    let callback = match OAuthCallbackServer::listen(OAuthCallbackServerOptions {
        port: Some(port.unwrap_or(0)),
        ..listen_options.clone()
    })
    .await
    {
        Ok(callback) => callback,
        Err(error) => {
            if loopback.port.is_some() || port.is_none() {
                return Err(error);
            }
            OAuthCallbackServer::listen(listen_options).await?
        }
    };
    let redirect_url = loopback
        .fixed_redirect_url
        .unwrap_or_else(|| callback.redirect_url.clone());
    Ok(McpLoopbackCallback {
        callback,
        redirect_url,
    })
}

/// Asks for the redirect URL, for when the browser cannot reach the loopback callback (for example over
/// SSH). Aborted once the callback arrives or the sign-in is cancelled. Resolving to `None` or an
/// empty string cancels the sign-in.
pub type PromptForRedirectUrl = Arc<
    dyn Fn(AbortSignal) -> BoxFuture<'static, Result<Option<String>, McpFailure>> + Send + Sync,
>;

pub struct LoopbackSignInWaitOptions<'a> {
    pub callback: &'a OAuthCallbackServer,
    /// The `Redirect` result of `start_mcp_sign_in`.
    pub authorization: &'a McpSignInRedirect,
    pub prompt_for_redirect_url: Option<PromptForRedirectUrl>,
    pub signal: Option<AbortSignal>,
}

/// Wait for the authorization response on a loopback callback server, or for a redirect URL the user
/// pastes from the browser address bar, whichever comes first. Aborting `signal` stops the wait with
/// `McpSignInCancelledError`.
pub async fn wait_for_loopback_sign_in(
    options: LoopbackSignInWaitOptions<'_>,
) -> Result<McpAuthorizationResponse, McpFailure> {
    let authorization = options.authorization;
    let controller = AbortController::new();
    let signal = match &options.signal {
        Some(outer) => AbortSignal::any(&[controller.signal(), outer.clone()]),
        None => controller.signal(),
    };
    let path = Url::parse(&authorization.redirect_url)
        .map_err(|_| McpFailure::Network("Invalid URL".into()))?
        .path()
        .to_owned();
    let from_browser = options
        .callback
        .wait_for_callback(&authorization.state, Some(&path))?;
    let from_user = async {
        match &options.prompt_for_redirect_url {
            Some(prompt) => {
                let input = prompt(signal.clone()).await?;
                match input.filter(|input| !crate::js::js_trim(input).is_empty()) {
                    Some(input) => response_from_redirect_url(&input, authorization),
                    None => Err(OAuthFailure::SignInCancelled.into()),
                }
            }
            None => {
                signal.cancelled().await;
                Err(OAuthFailure::SignInCancelled.into())
            }
        }
    };
    let outer = options.signal.clone();
    let result = cancellable(options.signal.as_ref(), async {
        tokio::select! {
            received = from_browser => received,
            pasted = from_user => pasted,
            () = async {
                match &outer {
                    Some(outer) => outer.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => Err(OAuthFailure::SignInCancelled.into()),
        }
    })
    .await;
    controller.abort();
    result
}

/// The authorization response in a redirect URL the user pasted from the browser address bar. Fails when
/// the URL is not on the sign-in's redirect URI, carries another `state`, or reports an error.
pub fn response_from_redirect_url(
    input: &str,
    authorization: &McpSignInRedirect,
) -> Result<McpAuthorizationResponse, McpFailure> {
    let url = Url::parse(crate::js::js_trim(input)).map_err(|_| {
        McpFailure::other("Expected the full redirect URL from the browser address bar")
    })?;
    let redirect_url = Url::parse(&authorization.redirect_url)
        .map_err(|_| McpFailure::Network("Invalid URL".into()))?;
    if url.origin() != redirect_url.origin() || url.path() != redirect_url.path() {
        return Err(McpFailure::other(
            "The redirect URL does not match this sign-in's redirect URI",
        ));
    }
    let query = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    if let Some(error) = query("error").filter(|error| !error.is_empty()) {
        return Err(McpFailure::other(
            query("error_description").unwrap_or(error),
        ));
    }
    if query("state").as_deref() != Some(authorization.state.as_str()) {
        return Err(McpFailure::other(
            "The redirect URL belongs to a different sign-in",
        ));
    }
    let code = query("code")
        .filter(|code| !code.is_empty())
        .ok_or_else(|| {
            McpFailure::other("The redirect URL does not contain an authorization code")
        })?;
    Ok(McpAuthorizationResponse {
        code,
        state: authorization.state.clone(),
        iss: query("iss").filter(|iss| !iss.is_empty()),
    })
}
