use crate::{fetch, support};

use std::{
    collections::VecDeque,
    error::Error,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use fetch::{FetchFn, response};
use pixy_ai::{
    auth::{
        context::EmptyAuthContext,
        oauth::{openai_codex::OpenAICodexOAuth, trusted_url::trusted_http_url},
        types::{
            AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthPrompt, LoginOptions, OAuthAuth,
            OAuthCredential,
        },
    },
    utils::http::HttpRequest,
};
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::Interaction;
use tokio::{net::TcpListener, time::Instant};
use tokio_util::sync::CancellationToken;

const USER_CODE: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const POLL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const TOKEN: &str = "https://auth.openai.com/oauth/token";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CALLBACK: &str = "http://localhost:1455/auth/callback";

type TestResult = Result<(), Box<dyn Error>>;

fn access_token(account: &str) -> String {
    let header = STANDARD.encode(br#"{"alg":"none"}"#);
    let payload = STANDARD.encode(
        json!({"https://api.openai.com/auth": {"chatgpt_account_id": account}}).to_string(),
    );
    format!("{header}.{payload}.signature")
}

fn token_response(account: &str) -> Value {
    json!({ "access_token": access_token(account), "refresh_token": "new-refresh", "expires_in": 3600 })
}

fn form(request: &HttpRequest) -> std::collections::HashMap<String, String> {
    url::form_urlencoded::parse(request.body_bytes.as_deref().unwrap())
        .into_owned()
        .collect()
}

fn select_device(prompt: AuthPrompt, _: CancellationToken) -> AuthFuture<'static, String> {
    assert!(matches!(prompt, AuthPrompt::Select { .. }));
    Box::pin(async { Ok("device_code".into()) })
}

fn assert_device_event(event: &AuthEvent, interval: f64) {
    assert_eq!(
        *event,
        AuthEvent::DeviceCode {
            user_code: "USER-CODE".into(),
            verification_uri: "https://auth.openai.com/codex/device".into(),
            interval_seconds: Some(interval),
            expires_in_seconds: Some(900),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
        }
    );
}

struct DeviceMock {
    replies: Mutex<VecDeque<(u16, String)>>,
    polls: Mutex<Vec<Instant>>,
    interval: Value,
    account: &'static str,
}

impl DeviceMock {
    fn new(
        interval: Value,
        account: &'static str,
        replies: impl IntoIterator<Item = (u16, String)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            polls: Mutex::new(Vec::new()),
            interval,
            account,
        })
    }

    fn oauth(self: &Arc<Self>) -> OpenAICodexOAuth {
        let mock = self.clone();
        OpenAICodexOAuth::new(
            Arc::new(EmptyAuthContext),
            Arc::new(FetchFn(move |request: &HttpRequest| {
                assert_eq!(request.method, "POST");
                match request.url.as_str() {
                    USER_CODE => {
                        assert_eq!(request.headers["content-type"], "application/json");
                        assert_eq!(request.body, json!({"client_id": CLIENT_ID}));
                        response(200, json!({
                            "device_auth_id": "device-id", "user_code": "USER-CODE", "interval": mock.interval,
                        }).to_string())
                    }
                    POLL => {
                        assert_eq!(request.headers["content-type"], "application/json");
                        assert_eq!(
                            request.body,
                            json!({"device_auth_id": "device-id", "user_code": "USER-CODE"})
                        );
                        mock.polls.lock().unwrap().push(Instant::now());
                        let (status, body) = mock
                            .replies
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or_else(|| (403, String::new()));
                        response(status, body)
                    }
                    TOKEN => {
                        assert_eq!(
                            request.headers["content-type"],
                            "application/x-www-form-urlencoded"
                        );
                        assert_eq!(
                            form(request),
                            [
                                ("grant_type".into(), "authorization_code".into()),
                                ("client_id".into(), CLIENT_ID.into()),
                                ("code".into(), "oauth-code".into()),
                                (
                                    "redirect_uri".into(),
                                    "https://auth.openai.com/deviceauth/callback".into()
                                ),
                                ("code_verifier".into(), "device-code-verifier".into()),
                            ]
                            .into()
                        );
                        response(200, token_response(mock.account).to_string())
                    }
                    url => panic!("unexpected request {url}"),
                }
            })),
            Arc::new(|_: &Url| panic!("device-code login opened a browser")),
        )
    }
}

fn pending() -> (u16, String) {
    (
        403,
        json!({"error": {"code": "deviceauth_authorization_pending"}}).to_string(),
    )
}

fn approved() -> (u16, String) {
    (200, json!({"authorization_code": "oauth-code", "code_verifier": "device-code-verifier", "code_challenge": "device-code-challenge"}).to_string())
}

fn unix_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64
}

#[tokio::test(start_paused = true)]
async fn logs_in_with_device_code_flow() -> TestResult {
    let mock = DeviceMock::new(json!("5"), "account-123", [pending(), approved()]);
    let events = Mutex::new(Vec::new());
    let interaction = Interaction {
        prompt: select_device,
        notify: |event| events.lock().unwrap().push(event),
    };
    let before = unix_millis();
    let start = Instant::now();
    let credential = mock
        .oauth()
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(
        *mock.polls.lock().unwrap(),
        [start, start + Duration::from_secs(5)]
    );
    let events = events.into_inner()?;
    assert_eq!(events.len(), 1);
    assert_device_event(&events[0], 5.0);
    assert_eq!(credential.access, access_token("account-123"));
    assert_eq!(credential.refresh, "new-refresh");
    assert_eq!(credential.extra["accountId"], "account-123");
    assert!((before + 3_600_000.0..=unix_millis() + 3_600_000.0).contains(&credential.expires));
    Ok(())
}

#[tokio::test]
async fn offers_browser_first_and_uses_selected_device_flow() -> TestResult {
    let mock = DeviceMock::new(json!(5), "account-456", [approved()]);
    let events = Mutex::new(Vec::new());
    let interaction = Interaction {
        prompt: |prompt, _| -> AuthFuture<'static, String> {
            let AuthPrompt::Select { message, options } = prompt else {
                panic!("expected login selection")
            };
            assert_eq!(message, "Select OpenAI Codex login method:");
            let entries: Vec<_> = options
                .iter()
                .map(|option| (option.id.as_str(), option.label.as_str()))
                .collect();
            assert_eq!(
                entries,
                [
                    ("browser", "Browser login (default)"),
                    ("device_code", "Device code login (headless)")
                ]
            );
            Box::pin(async { Ok("device_code".into()) })
        },
        notify: |event| events.lock().unwrap().push(event),
    };
    let credential = mock
        .oauth()
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.access, access_token("account-456"));
    assert_eq!(credential.refresh, "new-refresh");
    assert_eq!(credential.extra["accountId"], "account-456");
    let events = events.into_inner()?;
    assert_eq!(events.len(), 1);
    assert_device_event(&events[0], 5.0);
    Ok(())
}

#[tokio::test]
async fn cancels_when_login_method_selection_is_cancelled() {
    let oauth = OpenAICodexOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn(|_: &HttpRequest| panic!("unexpected fetch"))),
        Arc::new(|_: &Url| panic!("unexpected browser launch")),
    );
    let interaction = Interaction {
        prompt: |prompt, _| -> AuthFuture<'static, String> {
            assert!(matches!(prompt, AuthPrompt::Select { .. }));
            Box::pin(async {
                Err(AuthError::new(
                    AuthErrorKind::Cancelled,
                    "cancelled at selection",
                ))
            })
        },
        notify: |_| panic!("unexpected OAuth event"),
    };
    let result = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        result.err().expect("login was cancelled").message,
        "cancelled at selection"
    );
}

#[tokio::test(start_paused = true)]
async fn cancels_device_code_flow_while_waiting() -> TestResult {
    let mock = DeviceMock::new(json!(5), "acct", [pending()]);
    let oauth = mock.oauth();
    let signal = CancellationToken::new();
    let interaction = Interaction {
        prompt: select_device,
        notify: |_| {},
    };
    let login = oauth.login(&interaction, LoginOptions::default(), &signal);
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(mock.polls.lock().unwrap().len(), 1);
        signal.cancel();
    };
    let (result, ()) = tokio::join!(login, cancel);
    assert_eq!(
        result.err().expect("login was cancelled").message,
        "Login cancelled"
    );
    assert_eq!(mock.polls.lock().unwrap().len(), 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn times_out_device_code_flow_after_fifteen_minutes() -> TestResult {
    let mock = DeviceMock::new(json!(1800), "acct", [pending()]);
    let start = Instant::now();
    let interaction = Interaction {
        prompt: select_device,
        notify: |_| {},
    };
    let result = mock
        .oauth()
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        result.err().expect("device flow timed out").message,
        "Device flow timed out"
    );
    assert_eq!(Instant::now() - start, Duration::from_secs(900));
    assert_eq!(*mock.polls.lock().unwrap(), [start]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn treats_device_auth_403_and_404_as_pending() -> TestResult {
    let mock = DeviceMock::new(
        json!(1),
        "account-403-404",
        [
            (403, "forbidden".into()),
            (404, "not ready".into()),
            approved(),
        ],
    );
    let interaction = Interaction {
        prompt: select_device,
        notify: |_| {},
    };
    let credential = mock
        .oauth()
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.access, access_token("account-403-404"));
    assert_eq!(credential.refresh, "new-refresh");
    assert_eq!(credential.extra["accountId"], "account-403-404");
    assert_eq!(mock.polls.lock().unwrap().len(), 3);
    Ok(())
}

#[tokio::test]
async fn includes_response_body_in_device_auth_poll_failure() {
    let mock = DeviceMock::new(json!(5), "acct", [(500, "provider explosion".into())]);
    let interaction = Interaction {
        prompt: select_device,
        notify: |_| {},
    };
    let result = mock
        .oauth()
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        result.err().expect("poll failed").message,
        "OpenAI Codex device auth failed with status 500: body_len=18; body_format=text"
    );
}

#[tokio::test]
async fn does_not_write_token_refresh_failures_to_stderr() -> TestResult {
    let marker = "pixy-refresh-stderr-probe";
    if !std::env::args().any(|arg| arg == marker) {
        let output = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "openai_codex_oauth::does_not_write_token_refresh_failures_to_stderr",
                "--nocapture",
                "--skip",
                marker,
            ])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }

    let oauth = OpenAICodexOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn(|request: &HttpRequest| {
            assert_eq!(request.url, TOKEN);
            assert_eq!(form(request)["refresh_token"], "invalid-refresh-token");
            response(401, json!({"error": {"message": "Could not validate your token", "type": "invalid_request_error"}}).to_string())
        })),
        Arc::new(|_: &Url| panic!("unexpected browser launch")),
    );
    let credential = OAuthCredential {
        access: "invalid-access-token".into(),
        refresh: "invalid-refresh-token".into(),
        expires: 0.0,
        extra: Default::default(),
    };
    let result = oauth.refresh(&credential, &CancellationToken::new()).await;
    let error = result.err().expect("refresh failed");
    assert!(
        error
            .message
            .starts_with("OpenAI Codex token refresh failed (401)")
    );
    assert!(!error.message.contains("Could not validate your token"));
    assert!(
        error.message.ends_with("body_len=84; body_format=json"),
        "{}",
        error.message
    );
    Ok(())
}

#[tokio::test]
async fn keeps_token_values_out_of_incomplete_token_response_errors() -> TestResult {
    let oauth = OpenAICodexOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn(|_: &HttpRequest| {
            response(
                200,
                json!({"access_token": "leaked-access-value", "refresh_token": "leaked-refresh-value"})
                    .to_string(),
            )
        })),
        Arc::new(|_: &Url| panic!("unexpected browser launch")),
    );
    let credential = OAuthCredential {
        access: "old-access".into(),
        refresh: "old-refresh".into(),
        expires: 0.0,
        extra: Default::default(),
    };
    let error = oauth
        .refresh(&credential, &CancellationToken::new())
        .await
        .err()
        .ok_or("refresh accepted an incomplete response")?;
    assert!(!error.message.contains("leaked-"), "{}", error.message);
    assert!(error.message.contains("body_len="), "{}", error.message);
    Ok(())
}

async fn login_by_pasting(originator: Option<&str>) -> TestResult {
    let opened = Arc::new(Mutex::new(None::<Url>));
    let authorization = Mutex::new(None::<Url>);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let oauth = OpenAICodexOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn({
            let requests = requests.clone();
            move |request: &HttpRequest| {
                assert_eq!(request.url, TOKEN);
                requests.lock().unwrap().push(form(request));
                response(200, token_response("acct").to_string())
            }
        })),
        Arc::new({
            let opened = opened.clone();
            move |url: &Url| {
                *opened.lock().unwrap() = Some(url.clone());
            }
        }),
    );
    let interaction = Interaction {
        prompt: |prompt, _| -> AuthFuture<'static, String> {
            let result = match prompt {
                AuthPrompt::Select { .. } => "browser".into(),
                AuthPrompt::ManualCode { placeholder, .. } => {
                    assert_eq!(placeholder, CALLBACK);
                    let guard = authorization.lock().unwrap();
                    let state = guard
                        .as_ref()
                        .unwrap()
                        .query_pairs()
                        .find(|(name, _)| name == "state")
                        .unwrap()
                        .1;
                    format!("{CALLBACK}?code=pasted-code&state={state}")
                }
                other => panic!("unexpected prompt {other:?}"),
            };
            Box::pin(async { Ok(result) })
        },
        notify: |event| {
            let AuthEvent::AuthUrl { url, .. } = event else {
                panic!("expected auth URL");
            };
            *authorization.lock().unwrap() = Some(Url::parse(&url).unwrap());
        },
    };
    let credential = oauth
        .login(
            &interaction,
            LoginOptions {
                agent_name: originator,
                ..Default::default()
            },
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.extra["accountId"], "acct");
    let url = authorization.into_inner()?.ok_or("missing auth URL")?;
    assert_eq!(opened.lock().unwrap().as_ref(), Some(&url));
    assert_eq!(url.host_str(), Some("auth.openai.com"));
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        query["originator"],
        originator.unwrap_or(pixy_identity::OAUTH_CODEX_ORIGINATOR)
    );
    assert_eq!(query["redirect_uri"], CALLBACK);
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["state"].len(), 32);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["code"], "pasted-code");
    assert_eq!(requests[0]["redirect_uri"], CALLBACK);
    assert_eq!(
        query["code_challenge"],
        URL_SAFE_NO_PAD.encode(Sha256::digest(requests[0]["code_verifier"].as_bytes()))
    );
    Ok(())
}

#[tokio::test]
async fn uses_app_agent_name_as_browser_login_originator() -> TestResult {
    login_by_pasting(Some("my-app")).await
}

#[tokio::test]
async fn falls_back_to_pasted_redirect_when_fixed_port_is_taken() -> TestResult {
    let listener = match TcpListener::bind(("127.0.0.1", 1455)).await {
        Ok(listener) => Some(listener),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => None,
        Err(error) => return Err(error.into()),
    };
    let result = login_by_pasting(None).await;
    drop(listener);
    result
}

#[test]
fn normalizes_http_urls_and_rejects_other_schemes() {
    let url = trusted_http_url("https://EXAMPLE.com:443/a b").expect("HTTPS accepted");
    assert_eq!(url.as_str(), "https://example.com/a%20b");
    assert!(trusted_http_url("http://localhost").is_some());
    for url in [
        "file:///tmp/anything",
        "steam://run",
        "javascript:open()",
        "/relative",
    ] {
        assert!(trusted_http_url(url).is_none());
    }
}
