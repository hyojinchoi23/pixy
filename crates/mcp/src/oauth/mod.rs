pub mod auth_provider;
pub mod callback;
pub mod client_settings;
pub mod discovery;
pub mod errors;
pub mod flow;
pub mod loopback;
pub mod provider;
pub mod sign_in;
pub mod types;

pub use auth_provider::{
    McpAuthProvider, McpAuthProviderOptions, RefreshOptions, create_mcp_auth_provider,
    refresh_stored_tokens,
};
pub use callback::{
    CallbackWait, OAuthCallback, OAuthCallbackPage, OAuthCallbackServer,
    OAuthCallbackServerOptions, RenderPage,
};
pub use client_settings::{
    ClientRegistration, McpClientMetadataDocuments, McpOAuthClientOptions, McpOAuthServerStore,
    McpOAuthSettings, ignore_redirect,
};
pub use discovery::{
    AuthorizationServerDiscoveryOptions, DiscoveryKind, OAuthServerInfoOptions,
    ProtectedResourceOptions, build_authorization_server_discovery_urls,
    discover_authorization_server_metadata, discover_oauth_server_info,
    discover_protected_resource_metadata, parse_www_authenticate, resource_url_from_server_url,
    select_resource,
};
pub use errors::OAuthFailure;
pub use flow::{
    ExchangeCodeOptions, FormParams, InvalidateKind, OAuthClientMetadataDocument,
    OAuthClientProvider, OAuthFlowOptions, OAuthFlowResult, RegisterClientOptions,
    StartAuthorizationOptions, StartedAuthorization, TokenRequestOptions, adapt_oauth_provider,
    authorize_mcp, exchange_authorization_code, refresh_authorization, register_client,
    start_authorization, step_up_scope,
};
pub use loopback::{
    LoopbackSignInListenOptions, LoopbackSignInWaitOptions, McpLoopbackCallback,
    PromptForRedirectUrl, listen_for_loopback_sign_in, response_from_redirect_url,
    wait_for_loopback_sign_in,
};
pub use provider::{
    ClientMetadataDocumentFn, McpOAuthProvider, McpOAuthProviderOptions, McpOAuthState,
    McpOAuthStateStore, MemoryOAuthStateStore, RedirectHandler,
};
pub use sign_in::{
    McpAuthorizationResponse, McpSignInOptions, McpSignInRedirect, McpSignInStart,
    complete_mcp_sign_in, start_mcp_sign_in,
};
pub use types::{
    AuthorizationServerMetadata, OAuthChallenge, OAuthClientInformation, OAuthClientMetadata,
    OAuthDiscoveryState, OAuthProtectedResourceMetadata, OAuthServerInfo, OAuthTokens,
};
