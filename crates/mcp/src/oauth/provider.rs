use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::future::BoxFuture;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::oauth::flow::{InvalidateKind, OAuthClientMetadataDocument, OAuthClientProvider};
use crate::oauth::types::{
    AuthorizationServerMetadata, OAuthClientInformation, OAuthClientMetadata, OAuthDiscoveryState,
    OAuthTokens,
};
use crate::protocol::jsonrpc::McpFailure;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthState {
    pub server_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_information: Option<OAuthClientInformation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<OAuthTokens>,
    /// When the access token expires, in milliseconds since the epoch, from `expires_in` at the time it was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_expire_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_verifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<OAuthDiscoveryState>,
}

impl McpOAuthState {
    pub fn new(server_url: impl Into<String>) -> Self {
        Self {
            server_url: server_url.into(),
            client_information: None,
            tokens: None,
            tokens_expire_at: None,
            code_verifier: None,
            oauth_state: None,
            discovery: None,
        }
    }
}

pub trait McpOAuthStateStore: Send + Sync {
    fn load(&self) -> BoxFuture<'_, Result<Option<McpOAuthState>, McpFailure>>;

    fn save(&self, state: McpOAuthState) -> BoxFuture<'_, Result<(), McpFailure>>;
}

pub type RedirectHandler =
    Arc<dyn Fn(Url) -> BoxFuture<'static, Result<(), McpFailure>> + Send + Sync>;

pub type ClientMetadataDocumentFn = Arc<
    dyn Fn(
            Option<&AuthorizationServerMetadata>,
        ) -> Result<Option<OAuthClientMetadataDocument>, McpFailure>
        + Send
        + Sync,
>;

pub struct McpOAuthProviderOptions {
    pub server_url: String,
    pub redirect_url: String,
    /// `redirect_uris` defaults to `[redirect_url]`; empty `redirect_uris` counts as unset.
    pub client_metadata: OAuthClientMetadata,
    /// See `OAuthClientProvider::client_metadata_document`.
    pub client_metadata_document: Option<ClientMetadataDocumentFn>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    /// Default: a new `MemoryOAuthStateStore`.
    pub store: Option<Arc<dyn McpOAuthStateStore>>,
    pub on_redirect: RedirectHandler,
}

#[derive(Default)]
pub struct MemoryOAuthStateStore {
    value: Mutex<Option<McpOAuthState>>,
}

impl MemoryOAuthStateStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl McpOAuthStateStore for MemoryOAuthStateStore {
    fn load(&self) -> BoxFuture<'_, Result<Option<McpOAuthState>, McpFailure>> {
        Box::pin(async move {
            Ok(self
                .value
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone())
        })
    }

    fn save(&self, state: McpOAuthState) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            *self.value.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
            Ok(())
        })
    }
}

pub(crate) fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
}

/// Default stateful provider for one exact MCP server URL. Applications inject durable storage if needed.
pub struct McpOAuthProvider {
    redirect_url: String,
    client_metadata: OAuthClientMetadata,
    client_metadata_document: Option<ClientMetadataDocumentFn>,
    server_url: String,
    configured_client: Option<OAuthClientInformation>,
    store: Arc<dyn McpOAuthStateStore>,
    on_redirect: RedirectHandler,
    writes: tokio::sync::Mutex<()>,
}

impl McpOAuthProvider {
    pub fn new(options: McpOAuthProviderOptions) -> Result<Self, McpFailure> {
        let server_url = Url::parse(&options.server_url)
            .map_err(|_| McpFailure::Network("Invalid URL".into()))?
            .to_string();
        let mut client_metadata = options.client_metadata;
        if client_metadata.redirect_uris.is_empty() {
            client_metadata.redirect_uris = vec![options.redirect_url.clone()];
        }
        client_metadata
            .grant_types
            .get_or_insert_with(|| vec!["authorization_code".into(), "refresh_token".into()]);
        client_metadata
            .response_types
            .get_or_insert_with(|| vec!["code".into()]);
        let has_secret = options
            .client_secret
            .as_deref()
            .is_some_and(|secret| !secret.is_empty());
        client_metadata
            .token_endpoint_auth_method
            .get_or_insert_with(|| {
                if has_secret {
                    "client_secret_post"
                } else {
                    "none"
                }
                .into()
            });
        let configured_client = options
            .client_id
            .filter(|client_id| !client_id.is_empty())
            .map(|client_id| OAuthClientInformation {
                client_id,
                client_secret: options.client_secret.filter(|secret| !secret.is_empty()),
                ..OAuthClientInformation::default()
            });
        Ok(Self {
            redirect_url: options.redirect_url,
            client_metadata,
            client_metadata_document: options.client_metadata_document,
            server_url,
            configured_client,
            store: options
                .store
                .unwrap_or_else(|| Arc::new(MemoryOAuthStateStore::new())),
            on_redirect: options.on_redirect,
            writes: tokio::sync::Mutex::new(()),
        })
    }

    /// The `state` of the sign-in in progress, created on first use.
    pub async fn oauth_state(&self) -> Result<String, McpFailure> {
        if let Some(existing) = self.load().await?.oauth_state {
            return Ok(existing);
        }
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        let state = hex::encode(bytes);
        let stored = state.clone();
        self.update(move |mut value| {
            value.oauth_state = Some(stored);
            value
        })
        .await?;
        Ok(state)
    }

    async fn load(&self) -> Result<McpOAuthState, McpFailure> {
        drop(self.writes.lock().await);
        Ok(self.own(self.store.load().await?))
    }

    async fn update(
        &self,
        update: impl FnOnce(McpOAuthState) -> McpOAuthState,
    ) -> Result<(), McpFailure> {
        let _writing = self.writes.lock().await;
        let current = self.own(self.store.load().await?);
        self.store.save(update(current)).await
    }

    /// Stored state for another server URL is ignored so credentials never leak across servers.
    fn own(&self, state: Option<McpOAuthState>) -> McpOAuthState {
        match state {
            Some(state) if state.server_url == self.server_url => state,
            _ => McpOAuthState::new(self.server_url.clone()),
        }
    }
}

impl OAuthClientProvider for McpOAuthProvider {
    fn redirect_url(&self) -> String {
        self.redirect_url.clone()
    }

    fn client_metadata(&self) -> OAuthClientMetadata {
        self.client_metadata.clone()
    }

    fn client_metadata_document(
        &self,
        metadata: Option<&AuthorizationServerMetadata>,
    ) -> Result<Option<OAuthClientMetadataDocument>, McpFailure> {
        match &self.client_metadata_document {
            Some(document) => document(metadata),
            None => Ok(None),
        }
    }

    fn state(&self) -> BoxFuture<'_, Result<Option<String>, McpFailure>> {
        self.oauth_state().map(|state| state.map(Some)).boxed()
    }

    fn client_information(
        &self,
    ) -> BoxFuture<'_, Result<Option<OAuthClientInformation>, McpFailure>> {
        Box::pin(async move {
            if let Some(configured) = &self.configured_client {
                return Ok(Some(configured.clone()));
            }
            Ok(self.load().await?.client_information)
        })
    }

    fn save_client_information(
        &self,
        information: OAuthClientInformation,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            if self.configured_client.is_some() {
                return Ok(());
            }
            self.update(move |mut value| {
                value.client_information = Some(information);
                value
            })
            .await
        })
    }

    fn tokens(&self) -> BoxFuture<'_, Result<Option<OAuthTokens>, McpFailure>> {
        Box::pin(async move { Ok(self.load().await?.tokens) })
    }

    fn save_tokens(&self, tokens: OAuthTokens) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            let expires_at = tokens
                .expires_in
                .map(|expires_in| now_ms() + expires_in * 1000.0);
            self.update(move |mut value| {
                value.tokens = Some(tokens);
                value.tokens_expire_at = expires_at;
                value
            })
            .await
        })
    }

    fn redirect_to_authorization(&self, url: Url) -> BoxFuture<'_, Result<(), McpFailure>> {
        (self.on_redirect)(url)
    }

    fn save_code_verifier(&self, verifier: String) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            self.update(move |mut value| {
                value.code_verifier = Some(verifier);
                value
            })
            .await
        })
    }

    fn code_verifier(&self) -> BoxFuture<'_, Result<String, McpFailure>> {
        Box::pin(async move {
            self.load()
                .await?
                .code_verifier
                .filter(|verifier| !verifier.is_empty())
                .ok_or_else(|| McpFailure::other("No OAuth PKCE code verifier is stored"))
        })
    }

    fn invalidate_credentials(
        &self,
        kind: InvalidateKind,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            self.update(move |mut value| {
                if matches!(kind, InvalidateKind::All | InvalidateKind::Client) {
                    value.client_information = None;
                }
                if matches!(kind, InvalidateKind::All | InvalidateKind::Tokens) {
                    value.tokens = None;
                    value.tokens_expire_at = None;
                }
                if matches!(kind, InvalidateKind::All | InvalidateKind::Verifier) {
                    value.code_verifier = None;
                }
                if matches!(kind, InvalidateKind::All | InvalidateKind::Discovery) {
                    value.discovery = None;
                }
                if kind == InvalidateKind::All {
                    value.oauth_state = None;
                }
                value
            })
            .await
        })
    }

    fn save_discovery_state(
        &self,
        discovery: OAuthDiscoveryState,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            self.update(move |mut value| {
                value.discovery = Some(discovery);
                value
            })
            .await
        })
    }

    fn discovery_state(&self) -> BoxFuture<'_, Result<Option<OAuthDiscoveryState>, McpFailure>> {
        Box::pin(async move { Ok(self.load().await?.discovery) })
    }
}
