use crate::{fetch::FetchFn, oauth_support::*, support::Interaction};

use std::{
    collections::VecDeque,
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use pixy_ai::{
    auth::{
        oauth::xai::XaiOAuth,
        types::{AuthEvent, AuthFuture, AuthPrompt, LoginOptions, OAuthAuth, OAuthCredential},
    },
    utils::http::{Fetch, HttpRequest, HttpResponse},
};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const DEVICE_URL: &str = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";

fn device_code(overrides: Value) -> Value {
    let mut value = json!({
        "device_code": "device-code", "user_code": "ABCD-1234",
        "verification_uri": "https://accounts.x.ai/oauth2/device", "expires_in": 900, "interval": 5,
    });
    merge(&mut value, overrides);
    value
}

fn token(overrides: Value) -> Value {
    let mut value = json!({
        "access_token": "access-token", "refresh_token": "refresh-token",
        "expires_in": 21_600, "token_type": "Bearer",
    });
    merge(&mut value, overrides);
    value
}

fn merge(target: &mut Value, overrides: Value) {
    for (key, value) in overrides.as_object().into_iter().flatten() {
        if value.is_null() {
            target.as_object_mut().unwrap().remove(key);
        } else {
            target[key] = value.clone();
        }
    }
}

fn oauth(fetch: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> XaiOAuth {
    XaiOAuth::new(Arc::new(FetchFn(fetch)) as Arc<dyn Fetch>)
}

fn stored(refresh: &str) -> OAuthCredential {
    OAuthCredential {
        access: "old-access".into(),
        refresh: refresh.into(),
        expires: 0.0,
        extra: Default::default(),
    }
}

async fn login(
    oauth: &XaiOAuth,
    events: &Arc<Mutex<Vec<AuthEvent>>>,
    signal: &CancellationToken,
    on_event: impl Fn() + Send + Sync + 'static,
) -> pixy_ai::auth::types::AuthResultValue<OAuthCredential> {
    let events = events.clone();
    let interaction = Interaction {
        prompt: |_: AuthPrompt, _| -> AuthFuture<'static, String> { panic!("Unexpected prompt") },
        notify: move |event| {
            events.lock().unwrap().push(event);
            on_event();
        },
    };
    oauth
        .login(&interaction, LoginOptions::default(), signal)
        .await
}

fn device_event(uri: &str, interval: f64) -> AuthEvent {
    AuthEvent::DeviceCode {
        user_code: "ABCD-1234".into(),
        verification_uri: uri.into(),
        open_browser_on_confirm: None,
        copy_code_on_confirm: None,
        interval_seconds: Some(interval),
        expires_in_seconds: Some(900),
    }
}

#[tokio::test(start_paused = true)]
async fn uses_the_device_grant_delays_polling_and_handles_pending_and_slow_down() -> TestResult {
    let start = Instant::now();
    let polls = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(VecDeque::from([
        (400, json!({"error": "authorization_pending"})),
        (400, json!({"error": "slow_down", "interval": 10})),
        (200, token(json!({}))),
    ])));
    let oauth = oauth({
        let polls = polls.clone();
        move |request: &HttpRequest| match request.url.as_str() {
            DEVICE_URL => {
                let form = form(request);
                assert_eq!(form["client_id"], CLIENT_ID);
                assert_eq!(
                    form["scope"],
                    "openid profile email offline_access grok-cli:access api:access"
                );
                assert_eq!(form["referrer"], pixy_identity::EXTERNAL_XAI_OAUTH_REFERRER);
                json_response(200, device_code(json!({})))
            }
            TOKEN_URL => {
                polls.lock().unwrap().push(Instant::now() - start);
                let form = form(request);
                assert_eq!(
                    form["grant_type"],
                    "urn:ietf:params:oauth:grant-type:device_code"
                );
                assert_eq!(form["client_id"], CLIENT_ID);
                assert_eq!(form["device_code"], "device-code");
                let (status, body) = replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected token poll");
                json_response(status, body)
            }
            url => panic!("unexpected request: {url}"),
        }
    });
    let events = events();
    let before = unix_millis();
    let credential = login(&oauth, &events, &CancellationToken::new(), || {}).await?;
    assert_eq!(
        *events.lock().unwrap(),
        [device_event("https://accounts.x.ai/oauth2/device", 5.0)]
    );
    assert_eq!(*polls.lock().unwrap(), [5, 10, 20].map(Duration::from_secs));
    assert_eq!(credential.access, "access-token");
    assert_eq!(credential.refresh, "refresh-token");
    assert!(within(
        credential.expires,
        before + 21_600_000.0 - 300_000.0,
        unix_millis() + 21_600_000.0 - 300_000.0
    ));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn falls_back_to_the_default_poll_interval_when_the_response_reports_interval_zero()
-> TestResult {
    let start = Instant::now();
    let polls = Arc::new(Mutex::new(Vec::new()));
    let oauth = oauth({
        let polls = polls.clone();
        move |request: &HttpRequest| {
            if request.url == DEVICE_URL {
                return json_response(200, device_code(json!({"interval": 0})));
            }
            polls.lock().unwrap().push(Instant::now() - start);
            json_response(200, token(json!({})))
        }
    });
    login(&oauth, &events(), &CancellationToken::new(), || {}).await?;
    assert_eq!(*polls.lock().unwrap(), [Duration::from_secs(5)]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn prefers_verification_uri_complete_when_the_server_provides_it() -> TestResult {
    let oauth = oauth(|request: &HttpRequest| {
        if request.url == DEVICE_URL {
            return json_response(
                200,
                device_code(json!({
                    "verification_uri_complete": "https://accounts.x.ai/oauth2/device?user_code=ABCD-1234",
                })),
            );
        }
        json_response(200, token(json!({})))
    });
    let events = events();
    login(&oauth, &events, &CancellationToken::new(), || {}).await?;
    assert_eq!(
        *events.lock().unwrap(),
        [device_event(
            "https://accounts.x.ai/oauth2/device?user_code=ABCD-1234",
            5.0
        )]
    );
    Ok(())
}

#[tokio::test]
async fn rejects_a_non_https_verification_uri_complete() {
    let oauth = oauth(|_: &HttpRequest| {
        json_response(
            200,
            device_code(json!({
                "verification_uri_complete": "http://accounts.x.ai/oauth2/device?user_code=ABCD-1234",
            })),
        )
    });
    let error = login(&oauth, &events(), &CancellationToken::new(), || {})
        .await
        .err()
        .expect("login should fail");
    assert!(error.message.contains("Untrusted verification URI"));
}

#[tokio::test]
async fn rejects_a_non_https_verification_uri() {
    for uri in [
        "http://accounts.x.ai/oauth2/device",
        "file:///etc/passwd",
        "not a url",
    ] {
        let oauth = oauth(move |_: &HttpRequest| {
            json_response(200, device_code(json!({"verification_uri": uri})))
        });
        let error = login(&oauth, &events(), &CancellationToken::new(), || {})
            .await
            .err()
            .expect("login should fail");
        assert!(
            error.message.contains("Untrusted verification URI"),
            "{uri}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn fails_when_device_authorization_is_denied() {
    for code in ["access_denied", "authorization_denied"] {
        let count = Arc::new(AtomicUsize::new(0));
        let oauth = oauth({
            let count = count.clone();
            move |_: &HttpRequest| {
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    json_response(200, device_code(json!({"interval": 1})))
                } else {
                    json_response(400, json!({"error": code}))
                }
            }
        });
        let error = login(&oauth, &events(), &CancellationToken::new(), || {})
            .await
            .err()
            .expect("login should fail");
        assert_eq!(error.message, "xAI device authorization was denied");
    }
}

#[tokio::test(start_paused = true)]
async fn cancels_while_waiting_for_the_first_token_poll() {
    let count = Arc::new(AtomicUsize::new(0));
    let oauth = oauth({
        let count = count.clone();
        move |_: &HttpRequest| {
            count.fetch_add(1, Ordering::SeqCst);
            json_response(200, device_code(json!({})))
        }
    });
    let signal = CancellationToken::new();
    let cancel = signal.clone();
    let error = login(&oauth, &events(), &signal, move || cancel.cancel())
        .await
        .err()
        .expect("login should be cancelled");
    assert_eq!(error.message, "Login cancelled");
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn refreshes_tokens_and_preserves_an_unrotated_refresh_token() -> TestResult {
    let count = Arc::new(AtomicUsize::new(0));
    let oauth = oauth({
        let count = count.clone();
        move |request: &HttpRequest| {
            assert_eq!(request.url, TOKEN_URL);
            let form = form(request);
            assert_eq!(form["grant_type"], "refresh_token");
            assert_eq!(form["client_id"], CLIENT_ID);
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                assert_eq!(form["refresh_token"], "old-refresh");
                json_response(
                    200,
                    token(json!({"access_token": "new-access", "refresh_token": "new-refresh"})),
                )
            } else {
                assert_eq!(form["refresh_token"], "keep-refresh");
                json_response(
                    200,
                    token(json!({"access_token": "newer-access", "refresh_token": null})),
                )
            }
        }
    });
    let signal = CancellationToken::new();
    let rotated = oauth.refresh(&stored("old-refresh"), &signal).await?;
    let preserved = oauth.refresh(&stored("keep-refresh"), &signal).await?;
    assert_eq!(
        (rotated.refresh.as_str(), rotated.access.as_str()),
        ("new-refresh", "new-access")
    );
    assert_eq!(
        (preserved.refresh.as_str(), preserved.access.as_str()),
        ("keep-refresh", "newer-access")
    );
    assert_eq!(oauth.name(), "xAI (Grok/X subscription)");
    let auth = oauth.to_auth(&preserved).await?;
    assert_eq!(auth.api_key.as_deref(), Some("newer-access"));
    Ok(())
}

#[tokio::test]
async fn assumes_a_one_hour_lifetime_when_expires_in_is_missing() -> TestResult {
    let oauth = oauth(|_: &HttpRequest| json_response(200, token(json!({"expires_in": null}))));
    let before = unix_millis();
    let credential = oauth
        .refresh(&stored("old-refresh"), &CancellationToken::new())
        .await?;
    assert!(within(
        credential.expires,
        before + 3_600_000.0 - 300_000.0,
        unix_millis() + 3_600_000.0 - 300_000.0
    ));
    Ok(())
}

#[tokio::test]
async fn rejects_token_responses_with_missing_fields() {
    let oauth = oauth(|_: &HttpRequest| json_response(200, token(json!({"access_token": null}))));
    let error = oauth
        .refresh(&stored("old-refresh"), &CancellationToken::new())
        .await
        .err()
        .expect("refresh should fail");
    assert_eq!(
        error.message,
        "Invalid xAI OAuth response field: access_token"
    );
}

#[tokio::test]
async fn surfaces_the_upstream_error_code_and_description_on_refresh_failure() {
    let oauth = oauth(|_: &HttpRequest| {
        json_response(
            400,
            json!({"error": "invalid_grant", "error_description": "refresh token revoked"}),
        )
    });
    let error = oauth
        .refresh(&stored("old-refresh"), &CancellationToken::new())
        .await
        .err()
        .expect("refresh should fail");
    assert_eq!(
        error.message,
        "xAI OAuth token refresh failed (HTTP 400): invalid_grant"
    );
}
