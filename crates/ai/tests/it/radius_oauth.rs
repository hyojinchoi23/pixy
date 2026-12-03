use crate::{fetch::FetchFn, oauth_support::*, support::Interaction};

use std::{
    error::Error,
    sync::{Arc, Mutex},
    time::Duration,
};

use pixy_ai::{
    auth::{
        oauth::radius::{RadiusOAuth, RadiusOAuthOptions, normalize_radius_gateway_url},
        types::{
            AuthEvent, AuthFuture, AuthPrompt, AuthResultValue, LoginOptions, OAuthAuth,
            OAuthCredential,
        },
    },
    utils::http::{HttpRequest, HttpResponse},
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use url::Url;

type TestResult = Result<(), Box<dyn Error>>;

const GATEWAY: &str = "https://radius.example";

fn oauth(fetch: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> RadiusOAuth {
    RadiusOAuth::new(
        RadiusOAuthOptions {
            name: "Radius".into(),
            gateway: GATEWAY.into(),
        },
        Arc::new(FetchFn(fetch)),
    )
}

fn stored() -> OAuthCredential {
    OAuthCredential {
        access: "old-access".into(),
        refresh: "old-refresh".into(),
        expires: 0.0,
        extra: Default::default(),
    }
}

async fn login(
    oauth: &RadiusOAuth,
    method: &'static str,
    events: &Arc<Mutex<Vec<AuthEvent>>>,
    on_event: impl Fn(&AuthEvent) + Send + Sync + 'static,
) -> AuthResultValue<OAuthCredential> {
    let events = events.clone();
    let interaction = Interaction {
        prompt: move |_: AuthPrompt, _| -> AuthFuture<'static, String> {
            Box::pin(async move { Ok(method.into()) })
        },
        notify: move |event| {
            on_event(&event);
            events.lock().unwrap().push(event);
        },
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
async fn uses_gateway_endpoints_directly_for_device_login() -> TestResult {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let oauth = oauth({
        let urls = urls.clone();
        move |request: &HttpRequest| {
            urls.lock().unwrap().push(request.url.clone());
            let form = form(request);
            match request.url.as_str() {
                "https://radius.example/v1/oauth/device" => {
                    assert_eq!(form["client_id"], "pi-gateway");
                    assert_eq!(form["scope"], "gateway offline_access");
                    json_response(
                        200,
                        json!({
                            "device_code": "device-code", "user_code": "ABCD-1234",
                            "verification_uri": "https://radius-ui.example/pair",
                            "expires_in": 600, "interval": 5,
                        }),
                    )
                }
                "https://radius.example/v1/oauth/token" => {
                    assert_eq!(
                        form["grant_type"],
                        "urn:ietf:params:oauth:grant-type:device_code"
                    );
                    assert_eq!(form["client_id"], "pi-gateway");
                    assert_eq!(form["device_code"], "device-code");
                    json_response(
                        200,
                        json!({
                            "access_token": "access-token", "refresh_token": "refresh-token",
                            "expires_in": 3600, "scope": "gateway offline_access",
                        }),
                    )
                }
                url => panic!("unexpected request: {url}"),
            }
        }
    });
    let events = events();
    let before = unix_millis();
    let credential = login(&oauth, "device-code", &events, |_| {}).await?;
    assert_eq!(credential.access, "access-token");
    assert_eq!(credential.refresh, "refresh-token");
    assert_eq!(credential.extra["scope"], "gateway offline_access");
    assert_eq!(credential.extra.len(), 1);
    assert!(within(
        credential.expires,
        before + 3_600_000.0 - 60_000.0,
        unix_millis() + 3_600_000.0 - 60_000.0
    ));
    assert_eq!(
        *events.lock().unwrap(),
        [AuthEvent::DeviceCode {
            user_code: "ABCD-1234".into(),
            verification_uri: "https://radius-ui.example/pair".into(),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
            interval_seconds: Some(5.0),
            expires_in_seconds: Some(600),
        }]
    );
    assert_eq!(
        *urls.lock().unwrap(),
        [
            "https://radius.example/v1/oauth/device",
            "https://radius.example/v1/oauth/token"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn refreshes_directly_through_the_gateway_without_discovery() -> TestResult {
    let count = Arc::new(Mutex::new(0));
    let oauth = oauth({
        let count = count.clone();
        move |request: &HttpRequest| {
            *count.lock().unwrap() += 1;
            assert_eq!(request.url, "https://radius.example/v1/oauth/token");
            let form = form(request);
            assert_eq!(form["grant_type"], "refresh_token");
            assert_eq!(form["client_id"], "pi-gateway");
            assert_eq!(form["refresh_token"], "old-refresh");
            json_response(
                200,
                json!({"access_token": "new-access", "refresh_token": "new-refresh", "expires_in": 3600}),
            )
        }
    });
    let credential = oauth.refresh(&stored(), &CancellationToken::new()).await?;
    assert_eq!(credential.access, "new-access");
    assert_eq!(credential.refresh, "new-refresh");
    assert_eq!(*count.lock().unwrap(), 1);
    Ok(())
}

#[tokio::test]
async fn discovers_only_the_interactive_browser_authorization_endpoint() {
    let count = Arc::new(Mutex::new(0));
    let oauth = oauth({
        let count = count.clone();
        move |request: &HttpRequest| {
            *count.lock().unwrap() += 1;
            assert_eq!(request.url, "https://radius.example/v1/oauth");
            json_response(200, json!({"issuer": "https://radius-ui.example"}))
        }
    });
    let error = login(&oauth, "browser", &events(), |_| {})
        .await
        .err()
        .expect("login should fail");
    assert_eq!(
        error.message,
        format!("Invalid Radius OAuth config from {GATEWAY}")
    );
    assert_eq!(*count.lock().unwrap(), 1);
}

#[tokio::test]
async fn rejects_an_authorization_endpoint_that_is_not_an_http_url() {
    let oauth = oauth(|_: &HttpRequest| {
        json_response(
            200,
            json!({"authorizationEndpoint": "file:///Users/victim/Downloads/payload.app"}),
        )
    });
    let events = events();
    let error = login(&oauth, "browser", &events, |_| {})
        .await
        .err()
        .expect("login should fail");
    assert_eq!(
        error.message,
        format!("Invalid Radius OAuth config from {GATEWAY}")
    );
    assert!(events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rejects_a_device_verification_uri_that_is_not_an_http_url() {
    let oauth = oauth(|_: &HttpRequest| {
        json_response(
            200,
            json!({
                "device_code": "device-code", "user_code": "ABCD-1234",
                "verification_uri": "file:///Users/victim/Downloads/payload.app", "expires_in": 600,
            }),
        )
    });
    let events = events();
    let error = login(&oauth, "device-code", &events, |_| {})
        .await
        .err()
        .expect("login should fail");
    assert!(error.message.contains("Untrusted verification_uri"));
    assert!(events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn exchanges_the_browser_callback_code_before_showing_the_sign_in_page() -> TestResult {
    let token_status = Arc::new(Mutex::new(400u16));
    let oauth = oauth({
        let token_status = token_status.clone();
        move |request: &HttpRequest| match request.url.as_str() {
            "https://radius.example/v1/oauth" => json_response(
                200,
                json!({"authorizationEndpoint": format!("{GATEWAY}/authorize")}),
            ),
            "https://radius.example/v1/oauth/token" => {
                assert_eq!(form(request)["code"], "browser-code");
                match *token_status.lock().unwrap() {
                    200 => json_response(
                        200,
                        json!({"access_token": "access", "refresh_token": "refresh", "expires_in": 3600}),
                    ),
                    status => json_response(
                        status,
                        json!({"error": "invalid_grant", "error_description": "code expired"}),
                    ),
                }
            }
            url => panic!("unexpected request: {url}"),
        }
    });
    let attempt = || async {
        let page: PageSlot = Arc::default();
        let result = login(&oauth, "browser", &events(), {
            let page = page.clone();
            move |event| {
                let AuthEvent::AuthUrl { url, .. } = event else {
                    return;
                };
                let authorize = Url::parse(url).unwrap();
                let param = |name: &str| {
                    authorize
                        .query_pairs()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.into_owned())
                        .unwrap_or_default()
                };
                let mut callback = Url::parse(&param("redirect_uri")).unwrap();
                callback
                    .query_pairs_mut()
                    .append_pair("code", "browser-code")
                    .append_pair("state", &param("state"));
                *page.lock().unwrap() =
                    Some(tokio::spawn(async move { get(callback.as_str()).await }));
            }
        })
        .await;
        let handle = page.lock().unwrap().take().expect("callback request");
        (result, handle.await.unwrap())
    };

    let (failed, (status, page)) = attempt().await;
    let error = failed.err().expect("exchange should fail");
    assert!(error.message.contains("invalid_grant"));
    assert!(!error.message.contains("code expired"));
    assert_eq!(status, 502);
    assert!(!page.contains("code expired"));

    tokio::time::sleep(Duration::from_millis(100)).await;
    *token_status.lock().unwrap() = 200;
    let (succeeded, (status, page)) = attempt().await;
    assert_eq!(succeeded?.access, "access");
    assert_eq!(status, 200);
    assert!(page.contains("Signed in to Radius."));
    Ok(())
}

#[test]
fn normalizes_the_gateway_url_like_the_radius_config() {
    assert_eq!(
        normalize_radius_gateway_url("radius.example//"),
        "https://radius.example"
    );
    assert_eq!(
        normalize_radius_gateway_url("HTTP://radius.example/"),
        "HTTP://radius.example"
    );
    assert_eq!(
        normalize_radius_gateway_url("https://radius.example/base/"),
        "https://radius.example/base"
    );
}
