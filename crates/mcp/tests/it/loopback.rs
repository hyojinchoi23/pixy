use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pixy_mcp::abort::{AbortController, AbortSignal};
use pixy_mcp::oauth::{
    LoopbackSignInListenOptions, LoopbackSignInWaitOptions, McpLoopbackCallback, McpOAuthSettings,
    McpSignInOptions, McpSignInRedirect, McpSignInStart, OAuthFailure, PromptForRedirectUrl,
    complete_mcp_sign_in, listen_for_loopback_sign_in, response_from_redirect_url,
    start_mcp_sign_in, wait_for_loopback_sign_in,
};
use sha2::{Digest, Sha256};

use crate::oauth_support::{AuthorizationServer, Documents, MemoryServerStore, ServerOptions};

async fn listen_at(server_url: &str, documents: bool) -> McpLoopbackCallback {
    listen_for_loopback_sign_in(LoopbackSignInListenOptions {
        server_url: server_url.to_owned(),
        store: MemoryServerStore::shared(),
        settings: McpOAuthSettings::default(),
        client_metadata_documents: documents
            .then(|| Documents::shared("https://app.example/oauth", |_| true)),
        render_page: None,
    })
    .await
    .expect("listen")
}

fn pending(redirect_url: &str) -> McpSignInRedirect {
    McpSignInRedirect {
        authorization_url: "https://auth.example/authorize".into(),
        redirect_url: redirect_url.into(),
        state: "state-1".into(),
        scope: None,
    }
}

fn prompt(answer: impl Fn() -> Option<String> + Send + Sync + 'static) -> PromptForRedirectUrl {
    Arc::new(move |_signal: AbortSignal| {
        let answer = answer();
        Box::pin(async move { Ok(answer) })
    })
}

#[tokio::test]
async fn completes_through_the_loopback_callback_server() {
    let server = AuthorizationServer::start(ServerOptions::default());
    let store = MemoryServerStore::shared();
    let loopback = listen_for_loopback_sign_in(LoopbackSignInListenOptions {
        server_url: server.server_url(),
        store: store.clone(),
        settings: McpOAuthSettings::default(),
        client_metadata_documents: None,
        render_page: None,
    })
    .await
    .expect("listen");
    let redirect_url = loopback.redirect_url.clone();
    let shape = regex::Regex::new(r"^http://127\.0\.0\.1:\d+/callback$").expect("regex");
    assert!(shape.is_match(&redirect_url), "{redirect_url}");

    let mut options = McpSignInOptions::new(
        server.server_url(),
        store.clone(),
        redirect_url.clone(),
        "app",
    );
    options.fetch = Some(server.fetch());
    let McpSignInStart::Redirect(authorization) = start_mcp_sign_in(&options).await.expect("start")
    else {
        panic!("Expected the browser step");
    };
    let waiting = wait_for_loopback_sign_in(LoopbackSignInWaitOptions {
        callback: &loopback.callback,
        authorization: &authorization,
        prompt_for_redirect_url: None,
        signal: None,
    });
    let browsing = async {
        let location = server
            .authorize_in_browser(&authorization.authorization_url)
            .await;
        reqwest::get(location).await.expect("callback request");
    };
    let (response, ()) = tokio::join!(waiting, browsing);
    complete_mcp_sign_in(&options, &authorization, &response.expect("response"))
        .await
        .expect("complete");

    let state = pixy_mcp::oauth::McpOAuthStateStore::load(store.as_ref())
        .await
        .expect("load")
        .expect("state");
    assert_eq!(state.tokens.expect("tokens").access_token, "access-1");
    let registrations = server.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0]["redirect_uris"],
        serde_json::json!([redirect_url])
    );
    assert_eq!(
        registrations[0]["application_type"],
        serde_json::json!("native")
    );
    loopback.callback.close().await;
}

#[tokio::test]
async fn rejects_a_response_on_another_redirect_path() {
    let server_url = "https://mcp.example/mcp";
    let loopback = listen_at(server_url, true).await;
    let id = URL_SAFE_NO_PAD.encode(&Sha256::digest(server_url.as_bytes())[..9]);
    let authorization = pending(&format!("{}/{id}", loopback.redirect_url));
    let waiting = wait_for_loopback_sign_in(LoopbackSignInWaitOptions {
        callback: &loopback.callback,
        authorization: &authorization,
        prompt_for_redirect_url: None,
        signal: None,
    });
    let mixed_up = async {
        reqwest::get(format!("{}?code=c&state=state-1", loopback.redirect_url))
            .await
            .expect("callback request");
    };
    let (rejected, ()) = tokio::join!(waiting, mixed_up);
    let error = rejected.expect_err("another redirect path");
    assert!(
        error.message().contains("arrived on another redirect URI"),
        "{}",
        error.message()
    );
    loopback.callback.close().await;
}

#[tokio::test]
async fn takes_a_pasted_redirect_url_while_waiting_for_the_callback() {
    let loopback = listen_at("https://mcp.example/mcp", false).await;
    let redirect_url = loopback.redirect_url.clone();
    let authorization = pending(&redirect_url);
    let response = wait_for_loopback_sign_in(LoopbackSignInWaitOptions {
        callback: &loopback.callback,
        authorization: &authorization,
        prompt_for_redirect_url: Some(prompt(move || {
            Some(format!("{redirect_url}?code=pasted&state=state-1"))
        })),
        signal: None,
    })
    .await
    .expect("pasted");
    assert_eq!(response.code, "pasted");
    assert_eq!(response.state, "state-1");
    assert_eq!(response.iss, None);
    loopback.callback.close().await;
}

#[tokio::test]
async fn cancels_the_wait_and_an_empty_paste_cancels_too() {
    let loopback = listen_at("https://mcp.example/mcp", false).await;
    let authorization = pending(&loopback.redirect_url);
    let controller = AbortController::new();
    let aborting = controller.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        aborting.abort();
    });
    let error = wait_for_loopback_sign_in(LoopbackSignInWaitOptions {
        callback: &loopback.callback,
        authorization: &authorization,
        prompt_for_redirect_url: None,
        signal: Some(controller.signal()),
    })
    .await
    .expect_err("cancelled");
    assert_eq!(error.as_oauth(), Some(&OAuthFailure::SignInCancelled));

    let second = McpSignInRedirect {
        state: "state-2".into(),
        ..pending(&loopback.redirect_url)
    };
    let error = wait_for_loopback_sign_in(LoopbackSignInWaitOptions {
        callback: &loopback.callback,
        authorization: &second,
        prompt_for_redirect_url: Some(prompt(|| Some(String::new()))),
        signal: None,
    })
    .await
    .expect_err("empty paste");
    assert_eq!(error.as_oauth(), Some(&OAuthFailure::SignInCancelled));
    loopback.callback.close().await;
}

fn pasted_authorization() -> McpSignInRedirect {
    pending("http://127.0.0.1:1234/callback/server-id")
}

#[test]
fn reads_the_code_state_and_issuer() {
    let authorization = pasted_authorization();
    let response = response_from_redirect_url(
        &format!(
            " {}?code=c&state=state-1&iss=x ",
            authorization.redirect_url
        ),
        &authorization,
    )
    .expect("response");
    assert_eq!(response.code, "c");
    assert_eq!(response.state, "state-1");
    assert_eq!(response.iss.as_deref(), Some("x"));
}

#[test]
fn rejects_another_state_another_redirect_path_and_errors() {
    let authorization = pasted_authorization();
    let redirect_url = authorization.redirect_url.clone();
    let message = |input: &str| {
        response_from_redirect_url(input, &authorization)
            .expect_err("rejected")
            .message()
    };
    assert!(
        message(&format!("{redirect_url}?code=c&state=other"))
            .contains("belongs to a different sign-in")
    );
    assert!(
        message("http://127.0.0.1:1234/callback?code=c&state=state-1")
            .contains("does not match this sign-in's redirect URI")
    );
    assert!(message(&format!("{redirect_url}?error=access_denied")).contains("access_denied"));
    assert!(message("code=c").contains("Expected the full redirect URL"));
}
