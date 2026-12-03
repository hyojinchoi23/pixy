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
        context::{EmptyAuthContext, EnvContext},
        oauth::kimi_coding::KimiCodingOAuth,
        types::{
            AuthContext, AuthEvent, AuthFuture, AuthPrompt, AuthResultValue, LoginOptions,
            OAuthAuth, OAuthCredential,
        },
    },
    utils::http::{HttpRequest, HttpResponse},
};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

const CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
const HOST: &str = "https://auth.kimi.com";

fn authorization(overrides: Value) -> Value {
    let mut value = json!({
        "user_code": "ABCD-1234", "device_code": "device-code-123",
        "verification_uri": "https://www.kimi.com/code",
        "verification_uri_complete": "https://www.kimi.com/code?user_code=ABCD-1234",
        "interval": 5, "expires_in": 600,
    });
    for (key, entry) in overrides.as_object().into_iter().flatten() {
        value[key] = entry.clone();
    }
    value
}

fn oauth_with(
    context: Arc<dyn AuthContext>,
    fetch: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
) -> KimiCodingOAuth {
    KimiCodingOAuth::new(context, Arc::new(FetchFn(fetch)))
}

fn oauth(fetch: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> KimiCodingOAuth {
    oauth_with(Arc::new(EmptyAuthContext), fetch)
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
    oauth: &KimiCodingOAuth,
    events: &Arc<Mutex<Vec<AuthEvent>>>,
) -> AuthResultValue<OAuthCredential> {
    let events = events.clone();
    let interaction = Interaction {
        prompt: |_: AuthPrompt, _| -> AuthFuture<'static, String> {
            panic!("Kimi Code login should not prompt")
        },
        notify: move |event| events.lock().unwrap().push(event),
    };
    oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await
}

#[tokio::test(start_paused = true)]
async fn logs_in_with_the_device_authorization_flow() -> TestResult {
    let start = Instant::now();
    let polls = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(VecDeque::from([
        (400, json!({"error": "authorization_pending"})),
        (
            200,
            json!({"access_token": "access-token", "refresh_token": "refresh-token", "expires_in": 3600}),
        ),
    ])));
    let oauth = oauth({
        let polls = polls.clone();
        move |request: &HttpRequest| {
            if request.url == format!("{HOST}/api/oauth/device_authorization") {
                assert_eq!(request.method, "POST");
                assert_eq!(
                    request.headers["content-type"],
                    "application/x-www-form-urlencoded"
                );
                assert_eq!(request.headers["accept"], "application/json");
                assert_eq!(form(request)["client_id"], CLIENT_ID);
                return json_response(200, authorization(json!({})));
            }
            assert_eq!(request.url, format!("{HOST}/api/oauth/token"));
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
                .expect("unexpected token poll");
            json_response(status, body)
        }
    });
    let events = events();
    let before = unix_millis();
    let credential = login(&oauth, &events).await?;
    assert_eq!(
        *events.lock().unwrap(),
        [AuthEvent::DeviceCode {
            user_code: "ABCD-1234".into(),
            verification_uri: "https://www.kimi.com/code?user_code=ABCD-1234".into(),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
            interval_seconds: Some(5.0),
            expires_in_seconds: Some(600),
        }]
    );
    assert_eq!(*polls.lock().unwrap(), [5, 10].map(Duration::from_secs));
    assert_eq!(credential.access, "access-token");
    assert_eq!(credential.refresh, "refresh-token");
    assert!(within(
        credential.expires,
        before + 3_600_000.0,
        unix_millis() + 3_600_000.0
    ));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn fails_when_the_device_code_expires_or_the_user_denies_the_login() {
    for (code, fragment) in [("expired_token", "expired"), ("access_denied", "denied")] {
        let oauth = oauth(move |request: &HttpRequest| {
            if request.url.ends_with("/device_authorization") {
                json_response(200, authorization(json!({})))
            } else {
                json_response(400, json!({"error": code}))
            }
        });
        let error = login(&oauth, &events())
            .await
            .err()
            .expect("login should fail");
        assert!(error.message.contains(fragment), "{}", error.message);
    }
}

#[tokio::test(start_paused = true)]
async fn honors_the_kimi_code_oauth_host_override() -> TestResult {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let context = Arc::new(EnvContext::new(
        |name: &str| (name == "KIMI_CODE_OAUTH_HOST").then(|| "https://auth.example.com/".into()),
        None,
    ));
    let oauth = oauth_with(context, {
        let urls = urls.clone();
        move |request: &HttpRequest| {
            urls.lock().unwrap().push(request.url.clone());
            if request.url.ends_with("/device_authorization") {
                json_response(200, authorization(json!({"interval": 1})))
            } else {
                json_response(
                    200,
                    json!({"access_token": "a", "refresh_token": "r", "expires_in": 60}),
                )
            }
        }
    });
    let credential = login(&oauth, &events()).await?;
    assert_eq!(
        (credential.access.as_str(), credential.refresh.as_str()),
        ("a", "r")
    );
    assert_eq!(
        *urls.lock().unwrap(),
        [
            "https://auth.example.com/api/oauth/device_authorization",
            "https://auth.example.com/api/oauth/token"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn refreshes_tokens_and_returns_a_bearer_header_for_requests() -> TestResult {
    let oauth = oauth(|request: &HttpRequest| {
        assert_eq!(request.url, format!("{HOST}/api/oauth/token"));
        let form = form(request);
        assert_eq!(form["grant_type"], "refresh_token");
        assert_eq!(form["refresh_token"], "old-refresh");
        assert_eq!(form["client_id"], CLIENT_ID);
        json_response(
            200,
            json!({"access_token": "new-access", "refresh_token": "new-refresh", "expires_in": 3600}),
        )
    });
    let before = unix_millis();
    let credential = oauth
        .refresh(&stored("old-refresh"), &CancellationToken::new())
        .await?;
    assert_eq!(credential.access, "new-access");
    assert_eq!(credential.refresh, "new-refresh");
    assert!(credential.extra.is_empty());
    assert!(credential.expires >= before + 3_600_000.0);
    let auth = oauth.to_auth(&credential).await?;
    assert_eq!(auth.api_key, None);
    assert_eq!(
        auth.headers.get("Authorization"),
        Some(&Some("Bearer new-access".to_owned()))
    );
    assert_eq!(auth.headers.len(), 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn retries_refresh_on_429_and_fails_unauthorized_on_invalid_grant() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let retrying = oauth({
        let calls = calls.clone();
        move |_: &HttpRequest| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                json_response(429, json!({"error": "temporarily_unavailable"}))
            } else {
                json_response(
                    200,
                    json!({"access_token": "a", "refresh_token": "r", "expires_in": 60}),
                )
            }
        }
    });
    let start = Instant::now();
    let credential = retrying
        .refresh(&stored("old"), &CancellationToken::new())
        .await?;
    assert_eq!(credential.access, "a");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(Instant::now() - start, Duration::from_secs(1));

    let calls = Arc::new(AtomicUsize::new(0));
    let rejecting = oauth({
        let calls = calls.clone();
        move |_: &HttpRequest| {
            calls.fetch_add(1, Ordering::SeqCst);
            json_response(400, json!({"error": "invalid_grant"}))
        }
    });
    let error = rejecting
        .refresh(&stored("old"), &CancellationToken::new())
        .await
        .err()
        .expect("refresh should fail");
    assert!(error.message.contains("unauthorized"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_refresh_response_missing_a_field_names_the_field_without_echoing_token_values() {
    let oauth = oauth(|_: &HttpRequest| {
        json_response(
            200,
            json!({"access_token": "fake-secret-access", "refresh_token": "fake-secret-refresh"}),
        )
    });
    let error = oauth
        .refresh(&stored("old"), &CancellationToken::new())
        .await
        .err()
        .expect("refresh must fail");
    let message = error.to_string();
    assert!(message.contains("expires_in"), "{message}");
    assert!(!message.contains("fake-secret"), "{message}");
}
