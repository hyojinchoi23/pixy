use crate::{fetch::FetchFn, oauth_support::*, support::Interaction};

use std::{
    collections::VecDeque,
    error::Error,
    sync::{Arc, Mutex},
    time::Duration,
};

use pixy_ai::{
    auth::{
        oauth::meta::MetaOAuth,
        types::{AuthEvent, AuthFuture, AuthPrompt, LoginOptions, OAuthAuth, OAuthCredential},
    },
    utils::http::{HttpRequest, HttpResponse},
};
use serde_json::json;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

const CLIENT_ID: &str = "1031625952748946";
const DEVICE_AUTHORIZATION_URL: &str = "https://auth.meta.com/oidc/device/authorization/";
const DEVICE_TOKEN_URL: &str = "https://auth.meta.com/oidc/device/token/";
const MINT_URL: &str = "https://api.meta.ai/muse-code/key";
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

fn oauth(fetch: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> MetaOAuth {
    MetaOAuth::new(Arc::new(FetchFn(fetch)))
}

fn stored(refresh: &str, access: &str) -> OAuthCredential {
    OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: 1.0,
        extra: Default::default(),
    }
}

#[tokio::test(start_paused = true)]
async fn logs_in_with_the_device_flow_and_mints_a_model_api_key() -> TestResult {
    let start = Instant::now();
    let polls = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(VecDeque::from([
        (400, json!({"error": "authorization_pending"})),
        (
            200,
            json!({"access_token": "identity-token", "token_type": "Bearer"}),
        ),
    ])));
    let oauth = oauth({
        let polls = polls.clone();
        move |request: &HttpRequest| match request.url.as_str() {
            DEVICE_AUTHORIZATION_URL => {
                assert_eq!(request.method, "POST");
                assert_eq!(form(request)["client_id"], CLIENT_ID);
                json_response(
                    200,
                    json!({
                        "device_code": "device-code-123", "user_code": "ABCD-1234",
                        "verification_uri": "https://auth.meta.com/oauth/device/",
                        "verification_uri_complete": "https://auth.meta.com/oauth/device/?code=ABCD-1234",
                        "interval": 5, "expires_in": 600,
                    }),
                )
            }
            DEVICE_TOKEN_URL => {
                polls.lock().unwrap().push(Instant::now() - start);
                let form = form(request);
                assert_eq!(
                    form["grant_type"],
                    "urn:ietf:params:oauth:grant-type:device_code"
                );
                assert_eq!(form["client_id"], CLIENT_ID);
                assert_eq!(form["device_code"], "device-code-123");
                let (status, body) = replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected poll");
                json_response(status, body)
            }
            MINT_URL => {
                assert_eq!(request.method, "POST");
                assert_eq!(request.headers["authorization"], "Bearer identity-token");
                json_response(200, json!({"api_key": "LLM|minted-key"}))
            }
            url => panic!("unexpected fetch URL: {url}"),
        }
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let interaction = Interaction {
        prompt: |_: AuthPrompt, _| -> AuthFuture<'static, String> {
            panic!("Meta login should not prompt")
        },
        notify: {
            let events = events.clone();
            move |event| events.lock().unwrap().push(event)
        },
    };
    let before = unix_millis();
    let credential = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(
        events.lock().unwrap()[0],
        AuthEvent::DeviceCode {
            user_code: "ABCD-1234".into(),
            verification_uri: "https://auth.meta.com/oauth/device/?code=ABCD-1234".into(),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
            interval_seconds: Some(5.0),
            expires_in_seconds: Some(600),
        }
    );
    assert_eq!(*polls.lock().unwrap(), [5, 10].map(Duration::from_secs));
    assert_eq!(credential.refresh, "identity-token");
    assert_eq!(credential.access, "LLM|minted-key");
    assert!(credential.extra.is_empty());
    assert!(within(
        credential.expires,
        before + DAY_MS,
        unix_millis() + DAY_MS
    ));
    Ok(())
}

#[tokio::test]
async fn re_mints_the_api_key_from_the_stored_identity_token_on_refresh() -> TestResult {
    let oauth = oauth(|request: &HttpRequest| {
        assert_eq!(request.url, MINT_URL);
        assert_eq!(request.headers["authorization"], "Bearer identity-token");
        json_response(200, json!({"api_key": "LLM|fresh-key"}))
    });
    let before = unix_millis();
    let credential = oauth
        .refresh(
            &stored("identity-token", "LLM|old-key"),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.refresh, "identity-token");
    assert_eq!(credential.access, "LLM|fresh-key");
    assert!(within(
        credential.expires,
        before + DAY_MS,
        unix_millis() + DAY_MS
    ));
    Ok(())
}

#[tokio::test]
async fn reports_the_setup_url_when_meta_issues_no_key() {
    let oauth = oauth(|_: &HttpRequest| {
        json_response(
            200,
            json!({"require_payment": true, "action_url": "https://dev.meta.ai/billing"}),
        )
    });
    let error = oauth
        .refresh(&stored("identity-token", ""), &CancellationToken::new())
        .await
        .err()
        .expect("refresh should fail");
    assert!(
        error
            .message
            .contains("Complete setup at https://dev.meta.ai/billing")
    );
}

#[tokio::test]
async fn uses_the_minted_key_as_the_request_api_key() -> TestResult {
    let oauth = oauth(|_: &HttpRequest| panic!("to_auth made a request"));
    let auth = oauth.to_auth(&stored("identity-token", "LLM|key")).await?;
    assert_eq!(auth.api_key.as_deref(), Some("LLM|key"));
    assert!(auth.headers.is_empty() && auth.base_url.is_none());
    Ok(())
}
