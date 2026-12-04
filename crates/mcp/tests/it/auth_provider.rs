use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use pixy_mcp::auth_provider::{
    AuthProvider, McpFetch, McpHttpRequest, McpHttpResponse, SharedFetch, UnauthorizedContext,
};
use pixy_mcp::oauth::{
    ClientRegistration, McpAuthProvider, McpAuthProviderOptions, McpAuthorizationResponse,
    McpClientMetadataDocuments, McpOAuthSettings, McpOAuthState, McpSignInOptions,
    McpSignInRedirect, McpSignInStart, OAuthClientInformation, OAuthFailure, complete_mcp_sign_in,
    create_mcp_auth_provider, start_mcp_sign_in,
};
use pixy_mcp::protocol::jsonrpc::McpFailure;
use url::Url;

use crate::oauth_support::{
    AuthorizationServer, Documents, MemoryServerStore, ServerOptions, query,
};

const ROUTE: &str = "https://app.example/mcp/callback";
const LOOPBACK: &str = "http://127.0.0.1:1/callback";

fn base_options(server: &AuthorizationServer, redirect_url: &str) -> McpSignInOptions {
    let mut options = McpSignInOptions::new(
        server.server_url(),
        MemoryServerStore::shared(),
        redirect_url,
        "app",
    );
    options.fetch = Some(server.fetch());
    options
}

async fn start_redirect(options: &McpSignInOptions) -> McpSignInRedirect {
    match start_mcp_sign_in(options).await.expect("start") {
        McpSignInStart::Redirect(redirect) => redirect,
        McpSignInStart::Authorized => panic!("Expected the browser step"),
    }
}

async fn browse(
    server: &AuthorizationServer,
    authorization: &McpSignInRedirect,
) -> McpAuthorizationResponse {
    let location = server
        .authorize_in_browser(&authorization.authorization_url)
        .await;
    let params = query(&Url::parse(&location).expect("location"));
    McpAuthorizationResponse {
        code: params.get("code").unwrap_or_default().to_owned(),
        state: params.get("state").unwrap_or_default().to_owned(),
        iss: params
            .get("iss")
            .filter(|iss| !iss.is_empty())
            .map(str::to_owned),
    }
}

async fn sign_in(server: &AuthorizationServer, options: &McpSignInOptions) {
    let authorization = start_redirect(options).await;
    let response = browse(server, &authorization).await;
    complete_mcp_sign_in(options, &authorization, &response)
        .await
        .expect("complete");
}

fn unauthorized(server: &AuthorizationServer, token: &str) -> UnauthorizedContext {
    UnauthorizedContext {
        status: 401,
        www_authenticate: None,
        server_url: Url::parse(&server.server_url()).expect("server url"),
        fetch: server.fetch(),
        token: Some(token.to_owned()),
    }
}

fn provider(
    server: &AuthorizationServer,
    options: &McpSignInOptions,
    documents: Option<Arc<dyn McpClientMetadataDocuments>>,
    settings: McpOAuthSettings,
) -> Arc<McpAuthProvider> {
    create_mcp_auth_provider(McpAuthProviderOptions {
        server_url: options.server_url.clone(),
        store: options.store.clone(),
        client_name: options.client_name.clone(),
        client_uri: None,
        client_metadata_documents: documents,
        fetch: Some(server.fetch()),
        settings: Arc::new(move || Ok(settings.clone())),
        on_challenge: Arc::new(|_| {}),
        redirect_url: Some(options.redirect_url.clone()),
    })
}

fn required(error: &McpFailure) -> bool {
    matches!(error.as_oauth(), Some(OAuthFailure::AuthorizationRequired))
}

async fn state_of(options: &McpSignInOptions) -> McpOAuthState {
    options.store.load().await.expect("load").expect("state")
}

#[tokio::test]
async fn refreshes_a_rejected_token() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = base_options(&server, ROUTE);
    sign_in(&server, &options).await;
    let provider = provider(&server, &options, None, McpOAuthSettings::default());

    provider
        .on_unauthorized(unauthorized(&server, "access-1"))
        .await
        .expect("refresh");
    assert_eq!(provider.token().await.as_deref(), Some("access-2"));
    assert_eq!(
        server.token_requests()[1].get("client_id"),
        Some("client-1")
    );
}

#[tokio::test]
async fn leaves_a_pending_sign_in_usable_when_the_refresh_fails() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = base_options(&server, ROUTE);
    sign_in(&server, &options).await;
    let step_up = McpSignInOptions {
        challenge: Some(pixy_mcp::oauth::OAuthChallenge {
            error: Some("insufficient_scope".into()),
            scope: Some("more".into()),
            ..pixy_mcp::oauth::OAuthChallenge::default()
        }),
        ..options.clone()
    };
    let authorization = start_redirect(&step_up).await;
    let pending = state_of(&options).await;

    server.revoke_refresh_tokens();
    let provider = provider(&server, &options, None, McpOAuthSettings::default());
    let error = provider
        .on_unauthorized(unauthorized(&server, "access-1"))
        .await
        .expect_err("authorization required");
    assert!(required(&error));

    let state = state_of(&options).await;
    assert_eq!(state.oauth_state, pending.oauth_state);
    assert_eq!(state.code_verifier, pending.code_verifier);
    assert_eq!(server.registrations().len(), 1);
    let response = browse(&server, &authorization).await;
    complete_mcp_sign_in(&step_up, &authorization, &response)
        .await
        .expect("complete");
    assert_eq!(
        state_of(&options)
            .await
            .tokens
            .expect("tokens")
            .access_token,
        "access-2"
    );
}

#[tokio::test]
async fn does_not_register_a_client_to_refresh() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let options = base_options(&server, LOOPBACK);
    let documents = Documents::shared("https://app.example/oauth", |_| true);
    let with_documents = McpSignInOptions {
        client_metadata_documents: Some(documents),
        ..options.clone()
    };
    sign_in(&server, &with_documents).await;
    assert!(state_of(&options).await.client_information.is_none());

    let provider = provider(&server, &options, None, McpOAuthSettings::default());
    let error = provider
        .on_unauthorized(unauthorized(&server, "access-1"))
        .await
        .expect_err("authorization required");
    assert!(required(&error));
    assert!(server.registrations().is_empty());
    assert_eq!(server.authorizations().len(), 1);
}

async fn refreshes_the_tokens_of_a_document_that_lists_only_the_redirect_uri_passed(
    registration: ClientRegistration,
) {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let options = base_options(&server, ROUTE);
    let documents = Documents::shared("https://app.example/oauth", |redirect_url| {
        redirect_url == ROUTE
    });
    let settings = McpOAuthSettings {
        client_registration: Some(registration),
        ..McpOAuthSettings::default()
    };
    let signing_in = McpSignInOptions {
        settings: settings.clone(),
        client_metadata_documents: Some(documents.clone()),
        ..options.clone()
    };
    sign_in(&server, &signing_in).await;
    assert!(state_of(&options).await.client_information.is_none());

    let provider = provider(&server, &options, Some(documents), settings);
    provider
        .on_unauthorized(unauthorized(&server, "access-1"))
        .await
        .expect("refresh");
    assert_eq!(provider.token().await.as_deref(), Some("access-2"));
    assert_eq!(
        server.token_requests()[1].get("client_id"),
        Some("https://app.example/oauth/client.json")
    );
    assert_eq!(server.authorizations().len(), 1);
}

#[tokio::test]
async fn refreshes_the_tokens_of_a_document_that_lists_only_the_redirect_uri_passed_auto() {
    refreshes_the_tokens_of_a_document_that_lists_only_the_redirect_uri_passed(
        ClientRegistration::Auto,
    )
    .await;
}

#[tokio::test]
async fn refreshes_the_tokens_of_a_document_that_lists_only_the_redirect_uri_passed_cimd() {
    refreshes_the_tokens_of_a_document_that_lists_only_the_redirect_uri_passed(
        ClientRegistration::Cimd,
    )
    .await;
}

struct Pending {
    server: AuthorizationServer,
    options: McpSignInOptions,
    pending: McpOAuthState,
    provider: Arc<McpAuthProvider>,
}

async fn pending_sign_in() -> Pending {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = base_options(&server, ROUTE);
    sign_in(&server, &options).await;
    let step_up = McpSignInOptions {
        challenge: Some(pixy_mcp::oauth::OAuthChallenge {
            error: Some("insufficient_scope".into()),
            scope: Some("more".into()),
            ..pixy_mcp::oauth::OAuthChallenge::default()
        }),
        ..options.clone()
    };
    start_redirect(&step_up).await;
    let pending = state_of(&options).await;
    let provider = provider(&server, &options, None, McpOAuthSettings::default());
    Pending {
        server,
        options,
        pending,
        provider,
    }
}

#[tokio::test]
async fn drops_a_rejected_client_and_its_tokens_but_keeps_the_pending_sign_in() {
    let Pending {
        server,
        options,
        pending,
        provider,
    } = pending_sign_in().await;
    server.fail_next_refresh("invalid_client", None);
    let error = provider
        .on_unauthorized(unauthorized(&server, "access-1"))
        .await
        .expect_err("authorization required");
    assert!(required(&error));
    let state = state_of(&options).await;
    assert_eq!(state.oauth_state, pending.oauth_state);
    assert_eq!(state.code_verifier, pending.code_verifier);
    assert!(state.client_information.is_none());
    assert!(state.tokens.is_none());
    assert_eq!(server.registrations().len(), 1);
}

#[tokio::test]
async fn keeps_a_client_stored_while_the_rejected_refresh_ran() {
    let Pending {
        server,
        options,
        provider,
        ..
    } = pending_sign_in().await;
    let store = options.store.clone();
    server.fail_next_refresh(
        "invalid_client",
        Some(Box::new(move || {
            async move {
                if let Some(state) = store.load().await.expect("load") {
                    store
                        .save(McpOAuthState {
                            client_information: Some(OAuthClientInformation::registered(
                                "client-new",
                                vec![ROUTE.into()],
                            )),
                            ..state
                        })
                        .await
                        .expect("save");
                }
            }
            .boxed()
        })),
    );
    provider
        .on_unauthorized(unauthorized(&server, "access-1"))
        .await
        .expect("refresh");
    let state = state_of(&options).await;
    assert_eq!(
        state.client_information.expect("client").client_id,
        "client-new"
    );
    assert_eq!(
        server
            .token_requests()
            .last()
            .and_then(|request| request.get("client_id")),
        Some("client-new")
    );
    assert_eq!(provider.token().await.as_deref(), Some("access-2"));
}

#[tokio::test]
async fn keeps_the_tokens_and_the_pending_sign_in_after_a_server_error() {
    let Pending {
        server,
        options,
        pending,
        provider,
    } = pending_sign_in().await;
    server.fail_next_refresh("server_error", None);
    let error = provider
        .on_unauthorized(unauthorized(&server, "access-1"))
        .await
        .expect_err("authorization required");
    assert!(required(&error));
    let state = state_of(&options).await;
    assert_eq!(state.oauth_state, pending.oauth_state);
    assert_eq!(state.code_verifier, pending.code_verifier);
    assert_eq!(state.tokens.expect("tokens").access_token, "access-1");
}

struct Offline {
    inner: SharedFetch,
}

impl McpFetch for Offline {
    fn fetch(
        &self,
        request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>> {
        if request.url.path().ends_with("/token") {
            return Box::pin(async { Err(McpFailure::Network("fetch failed".into())) });
        }
        self.inner.fetch(request)
    }
}

#[tokio::test]
async fn keeps_the_tokens_and_the_pending_sign_in_after_a_network_error() {
    let Pending {
        server,
        options,
        pending,
        provider,
    } = pending_sign_in().await;
    let offline: SharedFetch = Arc::new(Offline {
        inner: server.fetch(),
    });
    let error = provider
        .on_unauthorized(UnauthorizedContext {
            fetch: offline,
            ..unauthorized(&server, "access-1")
        })
        .await
        .expect_err("authorization required");
    assert!(required(&error));
    let state = state_of(&options).await;
    assert_eq!(state.oauth_state, pending.oauth_state);
    assert_eq!(state.code_verifier, pending.code_verifier);
    assert_eq!(state.tokens.expect("tokens").access_token, "access-1");
}
