use crate::{fetch::FetchFn, oauth_support::*, support::Interaction};

use std::{
    error::Error,
    sync::{Arc, Mutex},
};

use pixy_ai::{
    auth::{
        context::EmptyAuthContext,
        oauth::openai_chatgpt::OpenAIChatGPTOAuth,
        types::{
            AuthEvent, AuthFuture, AuthPrompt, AuthResultValue, LoginOptions, OAuthAuth,
            OAuthCredential,
        },
    },
    utils::http::{Fetch, HttpRequest},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use url::Url;

type TestResult = Result<(), Box<dyn Error>>;

const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const REQUIRED_SCOPE: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const DEVICE_ID: &str = "e61bbe28-07ef-466d-8e5d-a344f94ab305";

fn token_response(scope: &str) -> Value {
    json!({
        "access_token": "access-token", "refresh_token": "refresh-token",
        "expires_in": 3600, "id_token": "id-token", "scope": scope,
    })
}

fn token_endpoint(requests: &Recorded, response: Value) -> Arc<dyn Fetch> {
    let requests = requests.clone();
    Arc::new(FetchFn(move |request: &HttpRequest| {
        assert_eq!(request.url, TOKEN_URL);
        requests.lock().unwrap().push(request.clone());
        json_response(200, response.clone())
    }))
}

fn oauth(fetch: Arc<dyn Fetch>) -> OpenAIChatGPTOAuth {
    OpenAIChatGPTOAuth::new(Arc::new(EmptyAuthContext), fetch).with_callback_port(0)
}

fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn connected() -> OAuthCredential {
    OAuthCredential {
        access: "old-access".into(),
        refresh: "old-refresh".into(),
        expires: 0.0,
        extra: [
            ("clientId".to_owned(), json!("oaiapp_existing")),
            (
                "scopes".to_owned(),
                json!(REQUIRED_SCOPE.split(' ').collect::<Vec<_>>()),
            ),
        ]
        .into_iter()
        .collect(),
    }
}

async fn login(
    oauth: &OpenAIChatGPTOAuth,
    callback_client_id: Option<&'static str>,
    options: LoginOptions<'_>,
) -> (AuthResultValue<OAuthCredential>, Option<Url>) {
    let authorize: Arc<Mutex<Option<Url>>> = Arc::default();
    let interaction = Interaction {
        prompt: {
            let authorize = authorize.clone();
            move |prompt, _| -> AuthFuture<'static, String> {
                assert!(matches!(prompt, AuthPrompt::ManualCode { .. }));
                let url = authorize
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("Authorization URL was not emitted before the callback prompt");
                let mut callback = Url::parse(&param(&url, "redirect_uri").unwrap()).unwrap();
                callback
                    .query_pairs_mut()
                    .append_pair("code", "authorization-code")
                    .append_pair("state", &param(&url, "state").unwrap());
                if let Some(client_id) = callback_client_id {
                    callback
                        .query_pairs_mut()
                        .append_pair("client_id", client_id);
                }
                Box::pin(async move { Ok(callback.to_string()) })
            }
        },
        notify: {
            let authorize = authorize.clone();
            move |event| {
                if let AuthEvent::AuthUrl { url, .. } = event {
                    *authorize.lock().unwrap() = Some(Url::parse(&url).unwrap());
                }
            }
        },
    };
    let result = oauth
        .login(&interaction, options, &CancellationToken::new())
        .await;
    let authorize = authorize.lock().unwrap().clone();
    (result, authorize)
}

fn with_device_id<'a>(
    id: &'a (dyn Fn() -> String + Send + Sync),
    agent_name: Option<&'a str>,
) -> LoginOptions<'a> {
    LoginOptions {
        get_device_id: Some(id),
        agent_name,
    }
}

#[tokio::test]
async fn registers_a_user_owned_client_and_stores_its_issued_id_and_granted_scopes() -> TestResult {
    let requests = recorded();
    let oauth = oauth(token_endpoint(&requests, token_response(REQUIRED_SCOPE)));
    let id = || DEVICE_ID.to_owned();
    let (result, authorize) = login(&oauth, Some("oaiapp_issued"), with_device_id(&id, None)).await;
    let credential = result?;
    let authorize = authorize.ok_or("no authorization url")?;
    assert_eq!(
        param(&authorize, "client_id").as_deref(),
        Some("dynamic_agent_client")
    );
    assert_eq!(
        param(&authorize, "agent_name_hint").as_deref(),
        Some("Pixy")
    );
    assert_eq!(
        param(&authorize, "ext_agent_host_id").as_deref(),
        Some(format!("urn:uuid:{DEVICE_ID}").as_str())
    );
    assert_eq!(param(&authorize, "scope").as_deref(), Some(REQUIRED_SCOPE));
    let redirect_uri = param(&authorize, "redirect_uri").ok_or("no redirect_uri")?;
    assert!(
        redirect_uri.starts_with("http://127.0.0.1:") && redirect_uri.ends_with("/auth/callback")
    );
    assert_eq!(
        param(&authorize, "resource").as_deref(),
        Some("https://api.openai.com/v1")
    );
    assert_eq!(
        param(&authorize, "code_challenge_method").as_deref(),
        Some("S256")
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let form = form(&requests[0]);
    assert_eq!(form["client_id"], "oaiapp_issued");
    assert_eq!(form["code"], "authorization-code");
    assert_eq!(form["resource"], "https://api.openai.com/v1");
    assert_eq!(form["redirect_uri"], redirect_uri);
    assert!(!form["code_verifier"].is_empty());
    assert_eq!(credential.access, "access-token");
    assert_eq!(credential.refresh, "refresh-token");
    assert_eq!(credential.extra["clientId"], "oaiapp_issued");
    assert_eq!(
        credential.extra["scopes"],
        json!(REQUIRED_SCOPE.split(' ').collect::<Vec<_>>())
    );
    Ok(())
}

#[tokio::test]
async fn uses_the_apps_agent_name_as_the_name_hint() -> TestResult {
    let oauth = oauth(token_endpoint(&recorded(), token_response(REQUIRED_SCOPE)));
    let id = || DEVICE_ID.to_owned();
    let (result, authorize) = login(
        &oauth,
        Some("oaiapp_issued"),
        with_device_id(&id, Some("my-app")),
    )
    .await;
    result?;
    assert_eq!(
        param(&authorize.ok_or("no authorization url")?, "agent_name_hint").as_deref(),
        Some("my-app")
    );
    Ok(())
}

#[tokio::test]
async fn rejects_registration_without_an_issued_client_id() {
    let requests = recorded();
    let oauth = oauth(token_endpoint(&requests, token_response(REQUIRED_SCOPE)));
    let id = || DEVICE_ID.to_owned();
    let (result, _) = login(&oauth, None, with_device_id(&id, None)).await;
    assert!(
        result
            .err()
            .expect("login should fail")
            .message
            .contains("registration callback did not contain an issued client ID")
    );
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rejects_a_token_response_that_did_not_grant_direct_token_use() {
    let oauth = oauth(token_endpoint(
        &recorded(),
        token_response("openid profile email offline_access resource.invoke"),
    ));
    let id = || DEVICE_ID.to_owned();
    let (result, _) = login(&oauth, Some("oaiapp_issued"), with_device_id(&id, None)).await;
    assert!(
        result
            .err()
            .expect("login should fail")
            .message
            .contains("grant did not include chatgpt.tokens.use.direct")
    );
}

#[tokio::test]
async fn requires_a_device_id_before_starting_authorization() {
    let oauth = oauth(token_endpoint(&recorded(), token_response(REQUIRED_SCOPE)));
    let (missing, authorize) = login(&oauth, None, LoginOptions::default()).await;
    assert!(
        missing
            .err()
            .expect("login should fail")
            .message
            .contains("requires a device ID")
    );
    assert!(authorize.is_none());
    let invalid = || "not-a-uuid".to_owned();
    let (result, authorize) = login(&oauth, None, with_device_id(&invalid, None)).await;
    assert!(
        result
            .err()
            .expect("login should fail")
            .message
            .contains("requires a device ID")
    );
    assert!(authorize.is_none());
}

#[tokio::test]
async fn requires_refresh_responses_to_rotate_the_refresh_token() {
    let mut response = token_response(REQUIRED_SCOPE);
    response.as_object_mut().unwrap().remove("refresh_token");
    let oauth = oauth(token_endpoint(&recorded(), response));
    let error = oauth
        .refresh(&connected(), &CancellationToken::new())
        .await
        .err()
        .expect("refresh should fail");
    assert!(
        error
            .message
            .contains("token response has invalid refresh_token")
    );
}

#[tokio::test]
async fn refreshes_with_the_credentials_issued_client_id_and_stores_replacement_scopes()
-> TestResult {
    let requests = recorded();
    let mut response = token_response(REQUIRED_SCOPE);
    response["access_token"] = json!("new-access");
    response["refresh_token"] = json!("new-refresh");
    let oauth = oauth(token_endpoint(&requests, response));
    let before = unix_millis();
    let credential = oauth
        .refresh(&connected(), &CancellationToken::new())
        .await?;
    assert!(within(
        credential.expires,
        before + (3600.0 - 180.0) * 1000.0,
        unix_millis() + (3600.0 - 180.0) * 1000.0
    ));
    let requests = requests.lock().unwrap();
    let form = form(&requests[0]);
    assert_eq!(form["grant_type"], "refresh_token");
    assert_eq!(form["client_id"], "oaiapp_existing");
    assert_eq!(form["refresh_token"], "old-refresh");
    assert_eq!(form["resource"], "https://api.openai.com/v1");
    assert!(!form.contains_key("scope"));
    assert_eq!(credential.access, "new-access");
    assert_eq!(credential.refresh, "new-refresh");
    assert_eq!(credential.extra["clientId"], "oaiapp_existing");
    assert_eq!(
        credential.extra["scopes"],
        json!(REQUIRED_SCOPE.split(' ').collect::<Vec<_>>())
    );
    Ok(())
}

#[tokio::test]
async fn fails_with_a_clear_error_when_the_callback_port_is_taken() -> TestResult {
    let blocker = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = blocker.local_addr()?.port();
    let oauth = OpenAIChatGPTOAuth::new(
        Arc::new(EmptyAuthContext),
        token_endpoint(&recorded(), token_response(REQUIRED_SCOPE)),
    )
    .with_callback_port(port);
    let id = || DEVICE_ID.to_owned();
    let (result, authorize) = login(&oauth, None, with_device_id(&id, None)).await;
    assert!(authorize.is_none());
    assert_eq!(
        result.err().expect("login should fail").message,
        format!(
            "Port {port} is in use, probably by an unfinished login in {conflict} or by the Codex CLI. Cancel that login and try again.",
            conflict = pixy_identity::OAUTH_CHAT_GPT_CALLBACK_CONFLICT,
        )
    );
    Ok(())
}

#[tokio::test]
async fn completes_through_the_browser_callback_and_serves_the_completion_page() -> TestResult {
    let oauth = oauth(token_endpoint(&recorded(), token_response(REQUIRED_SCOPE)));
    let id = || DEVICE_ID.to_owned();
    let page: PageSlot = Arc::default();
    let interaction = Interaction {
        prompt: |_, signal: CancellationToken| -> AuthFuture<'static, String> {
            Box::pin(async move {
                signal.cancelled().await;
                Err(pixy_ai::auth::types::AuthError::new(
                    pixy_ai::auth::types::AuthErrorKind::Cancelled,
                    "aborted",
                ))
            })
        },
        notify: {
            let page = page.clone();
            move |event| {
                let AuthEvent::AuthUrl { url, .. } = event else {
                    return;
                };
                let url = Url::parse(&url).unwrap();
                let mut callback = Url::parse(&param(&url, "redirect_uri").unwrap()).unwrap();
                callback
                    .query_pairs_mut()
                    .append_pair("code", "browser-code")
                    .append_pair("state", &param(&url, "state").unwrap())
                    .append_pair("client_id", "oaiapp_browser");
                *page.lock().unwrap() =
                    Some(tokio::spawn(async move { get(callback.as_str()).await }));
            }
        },
    };
    let credential = oauth
        .login(
            &interaction,
            with_device_id(&id, None),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.extra["clientId"], "oaiapp_browser");
    let handle = page.lock().unwrap().take().ok_or("no callback request")?;
    let (status, body) = handle.await?;
    assert_eq!(status, 200);
    assert!(body.contains("ChatGPT authentication completed. You can close this window."));
    Ok(())
}

#[tokio::test]
async fn exposes_the_chatgpt_subscription_identity() {
    let oauth = oauth(token_endpoint(&recorded(), token_response(REQUIRED_SCOPE)));
    assert_eq!(oauth.name(), "OpenAI (ChatGPT subscription)");
    assert!(oauth.is_subscription());
    assert_eq!(oauth.login_label(), Some("Sign in with ChatGPT"));
}

type CallbackOutcome = Arc<Mutex<Option<tokio::task::JoinHandle<(u16, u16, u16)>>>>;

#[tokio::test]
async fn ignores_error_callbacks_whose_state_does_not_match_the_current_login() -> TestResult {
    let oauth = oauth(token_endpoint(&recorded(), token_response(REQUIRED_SCOPE)));
    let id = || DEVICE_ID.to_owned();
    let outcome: CallbackOutcome = Arc::default();
    let interaction = Interaction {
        prompt: |_, signal: CancellationToken| -> AuthFuture<'static, String> {
            Box::pin(async move {
                signal.cancelled().await;
                Err(pixy_ai::auth::types::AuthError::new(
                    pixy_ai::auth::types::AuthErrorKind::Cancelled,
                    "aborted",
                ))
            })
        },
        notify: {
            let outcome = outcome.clone();
            move |event| {
                let AuthEvent::AuthUrl { url, .. } = event else {
                    return;
                };
                let url = Url::parse(&url).unwrap();
                let base = Url::parse(&param(&url, "redirect_uri").unwrap()).unwrap();
                let state = param(&url, "state").unwrap();
                *outcome.lock().unwrap() = Some(tokio::spawn(async move {
                    let with = |pairs: &[(&str, &str)]| {
                        let mut callback = base.clone();
                        callback
                            .query_pairs_mut()
                            .extend_pairs(pairs.iter().copied());
                        callback.to_string()
                    };
                    let forged_error =
                        get(&with(&[("error", "access_denied"), ("state", "forged")]))
                            .await
                            .0;
                    let stateless_error = get(&with(&[("error", "access_denied")])).await.0;
                    let good = get(&with(&[
                        ("code", "browser-code"),
                        ("state", &state),
                        ("client_id", "oaiapp_browser"),
                    ]))
                    .await
                    .0;
                    (forged_error, stateless_error, good)
                }));
            }
        },
    };
    let credential = oauth
        .login(
            &interaction,
            with_device_id(&id, None),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.extra["clientId"], "oaiapp_browser");
    let handle = outcome
        .lock()
        .unwrap()
        .take()
        .ok_or("no callback request")?;
    assert_eq!(handle.await?, (400, 400, 200));
    Ok(())
}
