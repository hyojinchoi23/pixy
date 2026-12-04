use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pixy_mcp::abort::AbortController;
use pixy_mcp::oauth::{
    ClientRegistration, McpAuthorizationResponse, McpOAuthSettings, McpSignInOptions,
    McpSignInRedirect, McpSignInStart, OAuthChallenge, OAuthFailure, complete_mcp_sign_in,
    start_mcp_sign_in,
};
use pixy_mcp::protocol::jsonrpc::McpFailure;
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

use crate::oauth_support::{
    AuthorizationServer, Documents, MemoryServerStore, RecordingStore, ServerOptions, query,
};
use crate::support::wait_for;

const ROUTE: &str = "https://app.example/mcp/callback";
const OTHER_ROUTE: &str = "https://relay.example/mcp/callback";
const LOOPBACK: &str = "http://127.0.0.1:1/callback";

fn documents() -> Arc<dyn pixy_mcp::oauth::McpClientMetadataDocuments> {
    Documents::shared("https://app.example/oauth", |redirect_url| {
        let url = Url::parse(redirect_url).expect("redirect url");
        url.host_str() == Some("127.0.0.1") && url.path() == "/callback"
    })
}

fn sign_in_options(server: &AuthorizationServer, settings: McpOAuthSettings) -> McpSignInOptions {
    let mut options = McpSignInOptions::new(
        server.server_url(),
        MemoryServerStore::shared(),
        ROUTE,
        "app",
    );
    options.settings = settings;
    options.fetch = Some(server.fetch());
    options
}

async fn start_redirect(options: &McpSignInOptions) -> McpSignInRedirect {
    match start_mcp_sign_in(options).await.expect("start") {
        McpSignInStart::Redirect(redirect) => redirect,
        McpSignInStart::Authorized => panic!("Expected the browser step"),
    }
}

fn route_response(location: &str) -> McpAuthorizationResponse {
    let url = Url::parse(location).expect("location");
    let params = query(&url);
    McpAuthorizationResponse {
        code: params.get("code").unwrap_or_default().to_owned(),
        state: params.get("state").unwrap_or_default().to_owned(),
        iss: params
            .get("iss")
            .filter(|iss| !iss.is_empty())
            .map(str::to_owned),
    }
}

async fn sign_in(server: &AuthorizationServer, options: &McpSignInOptions) -> McpSignInRedirect {
    let authorization = start_redirect(options).await;
    let response = route_response(
        &server
            .authorize_in_browser(&authorization.authorization_url)
            .await,
    );
    complete_mcp_sign_in(options, &authorization, &response)
        .await
        .expect("complete");
    authorization
}

fn client_id_of(authorization: &McpSignInRedirect) -> String {
    let url = Url::parse(&authorization.authorization_url).expect("authorization url");
    query(&url).get("client_id").unwrap_or_default().to_owned()
}

fn callback_id(server_url: &str) -> String {
    URL_SAFE_NO_PAD.encode(&Sha256::digest(server_url.as_bytes())[..9])
}

fn cimd_loopback(server: &AuthorizationServer, settings: McpOAuthSettings) -> McpSignInOptions {
    let mut options = sign_in_options(server, settings);
    options.redirect_url = LOOPBACK.into();
    options.client_metadata_documents = Some(documents());
    options
}

fn oauth_failure(error: &McpFailure) -> OAuthFailure {
    error.as_oauth().cloned().expect("an OAuth failure")
}

#[tokio::test]
async fn completes_in_a_second_call_with_the_same_store_and_a_persisted_redirect() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let mut options = sign_in_options(
        &server,
        McpOAuthSettings {
            scope: Some("issues:read".into()),
            ..McpOAuthSettings::default()
        },
    );

    let client_uri = "https://example.test/mcp-client";
    options.client_uri = Some(client_uri.to_owned());

    let started = start_redirect(&options).await;
    let authorization: McpSignInRedirect =
        serde_json::from_str(&serde_json::to_string(&started).expect("serialize")).expect("parse");
    assert_eq!(authorization, started);
    assert_eq!(authorization.redirect_url, ROUTE);
    assert_eq!(authorization.scope.as_deref(), Some("issues:read"));
    let url = Url::parse(&authorization.authorization_url).expect("url");
    assert_eq!(query(&url).get("state"), Some(authorization.state.as_str()));
    let registrations = server.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0]["client_name"], json!("app"));
    assert_eq!(registrations[0]["client_uri"], client_uri);
    assert_eq!(registrations[0]["redirect_uris"], json!([ROUTE]));
    assert_eq!(registrations[0]["application_type"], json!("web"));

    let response = route_response(
        &server
            .authorize_in_browser(&authorization.authorization_url)
            .await,
    );
    complete_mcp_sign_in(&options, &authorization, &response)
        .await
        .expect("complete");

    let tokens = options
        .store
        .load()
        .await
        .expect("load")
        .and_then(|state| state.tokens);
    let tokens = tokens.expect("tokens");
    assert_eq!(tokens.access_token, "access-1");
    assert_eq!(tokens.scope.as_deref(), Some("issues:read"));
    let requests = server.token_requests();
    assert_eq!(requests[0].get("redirect_uri"), Some(ROUTE));
    assert_eq!(requests[0].get("client_id"), Some("client-1"));
}

#[tokio::test]
async fn refreshes_the_stored_tokens_instead_of_redirecting() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = sign_in_options(&server, McpOAuthSettings::default());
    sign_in(&server, &options).await;

    assert_eq!(
        start_mcp_sign_in(&options).await.expect("start"),
        McpSignInStart::Authorized
    );
    assert_eq!(server.authorizations().len(), 1);
    assert_eq!(
        server.token_requests()[1].get("grant_type"),
        Some("refresh_token")
    );
    let state = options.store.load().await.expect("load").expect("state");
    assert_eq!(state.tokens.expect("tokens").access_token, "access-2");
}

#[tokio::test]
async fn refreshes_under_the_stores_refresh_lock() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let store = RecordingStore::shared(None);
    let mut options = sign_in_options(&server, McpOAuthSettings::default());
    options.store = store.clone();
    sign_in(&server, &options).await;

    assert_eq!(
        start_mcp_sign_in(&options).await.expect("start"),
        McpSignInStart::Authorized
    );
    let saves: Vec<_> = store
        .saves()
        .into_iter()
        .filter(|save| save.access_token.as_deref() == Some("access-2"))
        .collect();
    assert_eq!(saves.len(), 1);
    assert!(saves[0].locked);
}

#[tokio::test]
async fn goes_to_the_browser_step_when_another_process_holds_the_refresh_lock_for_too_long() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let mut options = sign_in_options(&server, McpOAuthSettings::default());
    options.store = RecordingStore::shared(Some(OAuthFailure::RefreshLockBusy.into()));
    sign_in(&server, &options).await;

    assert!(matches!(
        start_mcp_sign_in(&options).await.expect("start"),
        McpSignInStart::Redirect(_)
    ));
    assert_eq!(server.grant_types(), ["authorization_code"]);
}

#[tokio::test]
async fn fails_when_the_refresh_lock_fails_for_another_reason() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let lock_error = McpFailure::other("EACCES: permission denied");
    let mut options = sign_in_options(&server, McpOAuthSettings::default());
    options.store = RecordingStore::shared(Some(lock_error));

    let error = start_mcp_sign_in(&options).await.expect_err("lock failure");
    assert_eq!(error.message(), "EACCES: permission denied");
    assert!(server.registrations().is_empty());
    assert!(server.authorizations().is_empty());
}

#[tokio::test]
async fn refuses_to_complete_with_another_redirect_uri_than_the_authorization_request() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        ..ServerOptions::default()
    });
    let options = cimd_loopback(&server, McpOAuthSettings::default());
    let authorization = start_redirect(&options).await;
    let response = route_response(
        &server
            .authorize_in_browser(&authorization.authorization_url)
            .await,
    );
    let mut wrong = options.clone();
    wrong.redirect_url = "http://127.0.0.1:2/callback".into();
    let error = complete_mcp_sign_in(&wrong, &authorization, &response)
        .await
        .expect_err("redirect mismatch");
    assert!(
        error.message().contains(&format!(
            "but the authorization request used {}",
            authorization.redirect_url
        )),
        "{}",
        error.message()
    );
    assert!(server.token_requests().is_empty());
}

#[tokio::test]
async fn gives_every_sign_in_a_fresh_state_and_refuses_to_complete_a_superseded_one() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = sign_in_options(&server, McpOAuthSettings::default());
    let first = start_redirect(&options).await;
    let first_response =
        route_response(&server.authorize_in_browser(&first.authorization_url).await);
    let second = start_redirect(&options).await;
    assert_ne!(second.state, first.state);

    let error = complete_mcp_sign_in(&options, &first, &first_response)
        .await
        .expect_err("superseded");
    assert!(
        error
            .message()
            .contains("Another sign-in to this MCP server started since")
    );
    assert!(server.token_requests().is_empty());
}

#[tokio::test]
async fn refuses_a_response_with_another_state() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = sign_in_options(&server, McpOAuthSettings::default());
    let authorization = start_redirect(&options).await;
    let response = route_response(
        &server
            .authorize_in_browser(&authorization.authorization_url)
            .await,
    );
    let error = complete_mcp_sign_in(
        &options,
        &authorization,
        &McpAuthorizationResponse {
            state: "other".into(),
            ..response
        },
    )
    .await
    .expect_err("other state");
    assert!(error.message().contains("belongs to a different sign-in"));
    assert!(server.token_requests().is_empty());
}

#[tokio::test]
async fn refreshes_with_the_stored_client_from_another_redirect_uri() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = sign_in_options(&server, McpOAuthSettings::default());
    sign_in(&server, &options).await;

    let other = McpSignInOptions {
        redirect_url: OTHER_ROUTE.into(),
        ..options.clone()
    };
    assert_eq!(
        start_mcp_sign_in(&other).await.expect("start"),
        McpSignInStart::Authorized
    );
    assert_eq!(server.registrations().len(), 1);
    assert_eq!(
        server.token_requests()[1].get("client_id"),
        Some("client-1")
    );
    let state = options.store.load().await.expect("load").expect("state");
    assert_eq!(
        state.client_information.expect("client").client_id,
        "client-1"
    );
}

#[tokio::test]
async fn keeps_the_client_for_a_browser_step_on_its_redirect_uri() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = sign_in_options(&server, McpOAuthSettings::default());
    sign_in(&server, &options).await;
    server.revoke_refresh_tokens();

    let authorization = start_redirect(&options).await;
    assert_eq!(client_id_of(&authorization), "client-1");
    assert_eq!(server.registrations().len(), 1);
}

#[tokio::test]
async fn drops_the_client_and_its_tokens_for_a_browser_step_on_another_redirect_uri() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = sign_in_options(&server, McpOAuthSettings::default());
    sign_in(&server, &options).await;
    server.revoke_refresh_tokens();

    let other = McpSignInOptions {
        redirect_url: OTHER_ROUTE.into(),
        ..options.clone()
    };
    let authorization = start_redirect(&other).await;
    assert_eq!(client_id_of(&authorization), "client-2");
    assert_eq!(
        server.registrations()[1]["redirect_uris"],
        json!([OTHER_ROUTE])
    );
    let state = options.store.load().await.expect("load").expect("state");
    assert_eq!(
        state.client_information.expect("client").client_id,
        "client-2"
    );
    assert!(state.tokens.is_none());
}

#[tokio::test]
async fn does_not_refresh_with_a_registered_client_that_cimd_replaces() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let options = cimd_loopback(&server, McpOAuthSettings::default());
    let dcr = McpSignInOptions {
        settings: McpOAuthSettings {
            client_registration: Some(ClientRegistration::Dcr),
            ..McpOAuthSettings::default()
        },
        ..options.clone()
    };
    sign_in(&server, &dcr).await;
    let state = options.store.load().await.expect("load").expect("state");
    assert_eq!(
        state.client_information.expect("client").client_id,
        "client-1"
    );

    let cimd = McpSignInOptions {
        settings: McpOAuthSettings {
            client_registration: Some(ClientRegistration::Cimd),
            ..McpOAuthSettings::default()
        },
        ..options.clone()
    };
    let authorization = start_redirect(&cimd).await;
    assert_eq!(
        client_id_of(&authorization),
        "https://app.example/oauth/client.json"
    );
    assert_eq!(server.grant_types(), ["authorization_code"]);
    let state = options.store.load().await.expect("load").expect("state");
    assert!(state.client_information.is_none());
    assert!(state.tokens.is_none());
}

#[tokio::test]
async fn asks_for_the_granted_scope_plus_the_challenged_one_on_a_step_up_without_refreshing() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let mut options = sign_in_options(&server, McpOAuthSettings::default());
    options.challenge = Some(OAuthChallenge {
        scope: Some("issues:read".into()),
        ..OAuthChallenge::default()
    });
    sign_in(&server, &options).await;
    let state = options.store.load().await.expect("load").expect("state");
    assert_eq!(
        state.tokens.expect("tokens").scope.as_deref(),
        Some("issues:read")
    );

    let mut step_up = options.clone();
    step_up.challenge = Some(OAuthChallenge {
        error: Some("insufficient_scope".into()),
        scope: Some("issues:write".into()),
        ..OAuthChallenge::default()
    });
    let authorization = sign_in(&server, &step_up).await;
    assert_eq!(
        authorization.scope.as_deref(),
        Some("issues:read issues:write")
    );
    assert_eq!(
        server.grant_types(),
        ["authorization_code", "authorization_code"]
    );
    let state = options.store.load().await.expect("load").expect("state");
    assert_eq!(
        state.tokens.expect("tokens").scope.as_deref(),
        Some("issues:read issues:write")
    );
}

#[tokio::test]
async fn uses_a_document_when_the_server_supports_them_and_the_documents_list_the_redirect_uri() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let options = cimd_loopback(&server, McpOAuthSettings::default());
    let authorization = sign_in(&server, &options).await;
    assert_eq!(
        client_id_of(&authorization),
        "https://app.example/oauth/client.json"
    );
    assert_eq!(authorization.redirect_url, LOOPBACK);
    assert!(server.registrations().is_empty());
    assert_eq!(
        server.token_requests()[0].get("client_id"),
        Some("https://app.example/oauth/client.json")
    );
    let state = options.store.load().await.expect("load").expect("state");
    assert!(state.client_information.is_none());
}

#[tokio::test]
async fn uses_a_document_and_redirect_uri_specific_to_the_mcp_server_without_the_iss_parameter() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        ..ServerOptions::default()
    });
    let authorization = sign_in(
        &server,
        &cimd_loopback(&server, McpOAuthSettings::default()),
    )
    .await;
    let id = callback_id(&server.server_url());
    assert_eq!(
        client_id_of(&authorization),
        format!("https://app.example/oauth/{id}/client.json")
    );
    assert_eq!(authorization.redirect_url, format!("{LOOPBACK}/{id}"));
    assert_eq!(
        server.token_requests()[0].get("redirect_uri"),
        Some(format!("{LOOPBACK}/{id}").as_str())
    );
}

#[tokio::test]
async fn appends_the_server_specific_path_without_doubling_a_trailing_slash() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        ..ServerOptions::default()
    });
    let mut options = cimd_loopback(&server, McpOAuthSettings::default());
    options.redirect_url = format!("{LOOPBACK}/");
    options.client_metadata_documents =
        Some(Documents::shared("https://app.example/oauth", |_| true));
    let authorization = start_redirect(&options).await;
    let id = callback_id(&server.server_url());
    assert_eq!(authorization.redirect_url, format!("{LOOPBACK}/{id}"));
}

#[tokio::test]
async fn registers_dynamically_when_the_server_does_not_support_documents() {
    let server = AuthorizationServer::start(ServerOptions {
        iss_parameter: true,
        ..ServerOptions::default()
    });
    sign_in(
        &server,
        &cimd_loopback(&server, McpOAuthSettings::default()),
    )
    .await;
    assert_eq!(server.registrations().len(), 1);
    assert_eq!(
        server.authorizations()[0].get("client_id"),
        Some("client-1")
    );
}

#[tokio::test]
async fn registers_dynamically_when_the_documents_do_not_list_the_redirect_uri() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let mut options = cimd_loopback(&server, McpOAuthSettings::default());
    options.redirect_url = ROUTE.into();
    sign_in(&server, &options).await;
    assert_eq!(server.registrations().len(), 1);
}

#[tokio::test]
async fn registers_dynamically_without_documents_or_with_a_client_name() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let mut without = cimd_loopback(&server, McpOAuthSettings::default());
    without.client_metadata_documents = None;
    sign_in(&server, &without).await;
    let named = cimd_loopback(
        &server,
        McpOAuthSettings {
            client_name: Some("Other".into()),
            ..McpOAuthSettings::default()
        },
    );
    sign_in(&server, &named).await;
    let registrations = server.registrations();
    assert_eq!(registrations.len(), 2);
    assert_eq!(registrations[0]["client_name"], json!("app"));
    assert_eq!(registrations[1]["client_name"], json!("Other"));
}

async fn refreshes_the_tokens_of_a_document_that_lists_only_an_https_route(
    registration: ClientRegistration,
) {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let mut options = sign_in_options(
        &server,
        McpOAuthSettings {
            client_registration: Some(registration),
            ..McpOAuthSettings::default()
        },
    );
    options.client_metadata_documents = Some(Documents::shared(
        "https://app.example/oauth",
        |redirect_url| redirect_url == ROUTE,
    ));
    let authorization = sign_in(&server, &options).await;
    assert_eq!(
        client_id_of(&authorization),
        "https://app.example/oauth/client.json"
    );
    let state = options.store.load().await.expect("load").expect("state");
    assert!(state.client_information.is_none());

    assert_eq!(
        start_mcp_sign_in(&options).await.expect("start"),
        McpSignInStart::Authorized
    );
    assert_eq!(server.authorizations().len(), 1);
    let requests = server.token_requests();
    assert_eq!(requests[1].get("grant_type"), Some("refresh_token"));
    assert_eq!(
        requests[1].get("client_id"),
        Some("https://app.example/oauth/client.json")
    );
    let state = options.store.load().await.expect("load").expect("state");
    assert_eq!(state.tokens.expect("tokens").access_token, "access-2");
}

#[tokio::test]
async fn refreshes_the_tokens_of_a_document_that_lists_only_an_https_route_auto() {
    refreshes_the_tokens_of_a_document_that_lists_only_an_https_route(ClientRegistration::Auto)
        .await;
}

#[tokio::test]
async fn refreshes_the_tokens_of_a_document_that_lists_only_an_https_route_cimd() {
    refreshes_the_tokens_of_a_document_that_lists_only_an_https_route(ClientRegistration::Cimd)
        .await;
}

#[tokio::test]
async fn fails_with_cimd_when_the_server_does_not_support_documents() {
    let server = AuthorizationServer::start(ServerOptions {
        iss_parameter: true,
        ..ServerOptions::default()
    });
    let options = cimd_loopback(
        &server,
        McpOAuthSettings {
            client_registration: Some(ClientRegistration::Cimd),
            ..McpOAuthSettings::default()
        },
    );
    let error = start_mcp_sign_in(&options)
        .await
        .expect_err("cimd unsupported");
    assert!(
        error
            .message()
            .contains("does not support Client ID Metadata Documents")
    );
    assert!(server.registrations().is_empty());
}

#[tokio::test]
async fn fails_with_cimd_when_the_documents_do_not_list_the_redirect_uri() {
    let server = AuthorizationServer::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
    });
    let mut options = cimd_loopback(
        &server,
        McpOAuthSettings {
            client_registration: Some(ClientRegistration::Cimd),
            ..McpOAuthSettings::default()
        },
    );
    options.redirect_url = ROUTE.into();
    let error = start_mcp_sign_in(&options).await.expect_err("not listed");
    assert!(
        error
            .message()
            .contains("needs Client ID Metadata Documents that list the redirect URI")
    );
    assert!(server.registrations().is_empty());
}

#[tokio::test]
async fn cancels_a_start_whose_request_does_not_answer() {
    let server = AuthorizationServer::start(ServerOptions::default());
    server.stall("/register");
    let controller = AbortController::new();
    let mut options = sign_in_options(&server, McpOAuthSettings::default());
    options.signal = Some(controller.signal());
    let aborting = controller.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        aborting.abort();
    });
    let error = start_mcp_sign_in(&options).await.expect_err("cancelled");
    assert_eq!(oauth_failure(&error), OAuthFailure::SignInCancelled);
}

#[tokio::test]
async fn cancels_a_completion_whose_token_request_does_not_answer() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let options = sign_in_options(&server, McpOAuthSettings::default());
    let authorization = start_redirect(&options).await;
    let response = route_response(
        &server
            .authorize_in_browser(&authorization.authorization_url)
            .await,
    );
    server.stall("/token");
    let controller = AbortController::new();
    let mut aborting_options = options.clone();
    aborting_options.signal = Some(controller.signal());
    let aborting = controller.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        aborting.abort();
    });
    let error = complete_mcp_sign_in(&aborting_options, &authorization, &response)
        .await
        .expect_err("cancelled");
    assert_eq!(oauth_failure(&error), OAuthFailure::SignInCancelled);
}

#[tokio::test]
async fn cancels_at_once_while_another_process_holds_the_refresh_lock_and_refreshes_nothing() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let recording = RecordingStore::shared(None);
    let mut options = sign_in_options(&server, McpOAuthSettings::default());
    options.store = recording.clone();
    sign_in(&server, &options).await;

    let release = recording.hold();
    let controller = AbortController::new();
    let mut cancelling = options.clone();
    cancelling.signal = Some(controller.signal());
    let aborting = controller.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        aborting.abort();
    });
    let error = start_mcp_sign_in(&cancelling).await.expect_err("cancelled");
    assert_eq!(oauth_failure(&error), OAuthFailure::SignInCancelled);

    release.release();
    assert!(wait_for(|| recording.lock_runs_finished()).await);
    assert!(!recording.is_locked());
    assert_eq!(server.grant_types(), ["authorization_code"]);
    assert_eq!(server.authorizations().len(), 1);
}

#[tokio::test]
async fn fails_at_once_with_an_aborted_signal() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let controller = AbortController::new();
    controller.abort();
    let mut options = sign_in_options(&server, McpOAuthSettings::default());
    options.signal = Some(controller.signal());
    let error = start_mcp_sign_in(&options).await.expect_err("aborted");
    assert_eq!(oauth_failure(&error), OAuthFailure::SignInCancelled);
    assert!(server.registrations().is_empty());
}
