use crate::{fetch::FetchFn, oauth_support::*, support::Interaction};

use std::{
    error::Error,
    io::{Error as IoError, ErrorKind as IoErrorKind},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::future::BoxFuture;
use pixy_ai::{
    auth::{
        context::EmptyAuthContext,
        oauth::anthropic::AnthropicOAuth,
        types::{
            AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthPrompt, LoginOptions, OAuthAuth,
            OAuthCredential,
        },
    },
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use url::Url;

type TestResult = Result<(), Box<dyn Error>>;

const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";

fn token_fetch(requests: &Recorded) -> Arc<dyn Fetch> {
    let requests = requests.clone();
    Arc::new(FetchFn(move |request: &HttpRequest| {
        assert_eq!(request.url, TOKEN_URL);
        assert_eq!(request.method, "POST");
        requests.lock().unwrap().push(request.clone());
        json_response(
            200,
            json!({"access_token": "access-token", "refresh_token": "refresh-token", "expires_in": 3600}),
        )
    }))
}

fn auth_url(events: &[AuthEvent]) -> Option<Url> {
    events.iter().find_map(|event| match event {
        AuthEvent::AuthUrl { url, .. } => Url::parse(url).ok(),
        _ => None,
    })
}

fn param(url: &Url, name: &str) -> String {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

fn stored(access: &str, refresh: &str) -> OAuthCredential {
    OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: 0.0,
        extra: Default::default(),
    }
}

#[tokio::test]
async fn keeps_the_localhost_redirect_uri_for_manual_callback_login() -> TestResult {
    let requests = recorded();
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), token_fetch(&requests));
    let events = events();
    let interaction = Interaction {
        prompt: {
            let events = events.clone();
            move |prompt, _| -> AuthFuture<'static, String> {
                match prompt {
                    AuthPrompt::Select { .. } => Box::pin(async { Ok("browser".into()) }),
                    AuthPrompt::ManualCode { .. } => {
                        let url = auth_url(&events.lock().unwrap()).expect("auth url");
                        let reply = format!(
                            "{}?code=manual-code&state={}",
                            param(&url, "redirect_uri"),
                            param(&url, "state")
                        );
                        Box::pin(async move { Ok(reply) })
                    }
                    other => panic!("unexpected prompt: {other:?}"),
                }
            }
        },
        notify: {
            let events = events.clone();
            move |event| events.lock().unwrap().push(event)
        },
    };
    let credential = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.access, "access-token");
    assert_eq!(credential.refresh, "refresh-token");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let url = auth_url(&events.lock().unwrap()).ok_or("missing auth url")?;
    let redirect_uri = param(&url, "redirect_uri");
    assert!(redirect_uri.starts_with("http://localhost:") && redirect_uri.ends_with("/callback"));
    assert_eq!(requests[0].body["grant_type"], "authorization_code");
    assert_eq!(requests[0].body["code"], "manual-code");
    assert_eq!(requests[0].body["redirect_uri"], redirect_uri);
    Ok(())
}

#[tokio::test]
async fn offers_browser_login_first_and_uses_the_selected_copy_code_flow() -> TestResult {
    let requests = recorded();
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), token_fetch(&requests));
    let events = events();
    let selections = Arc::new(Mutex::new(Vec::new()));
    let interaction = Interaction {
        prompt: {
            let events = events.clone();
            let selections = selections.clone();
            move |prompt, _| -> AuthFuture<'static, String> {
                match prompt {
                    AuthPrompt::Select { message, options } => {
                        selections.lock().unwrap().push((
                            message,
                            options
                                .into_iter()
                                .map(|option| (option.id, option.label))
                                .collect::<Vec<_>>(),
                        ));
                        Box::pin(async { Ok("copy_code".into()) })
                    }
                    AuthPrompt::ManualCode { .. } => {
                        let url = auth_url(&events.lock().unwrap()).expect("auth url");
                        let reply = format!("copied-code#{}", param(&url, "state"));
                        Box::pin(async move { Ok(reply) })
                    }
                    other => panic!("unexpected prompt: {other:?}"),
                }
            }
        },
        notify: {
            let events = events.clone();
            move |event| events.lock().unwrap().push(event)
        },
    };
    let credential = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.access, "access-token");
    let url = auth_url(&events.lock().unwrap()).ok_or("missing auth url")?;
    assert_eq!(
        param(&url, "redirect_uri"),
        "https://platform.claude.com/oauth/code/callback"
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["code"], "copied-code");
    assert_eq!(requests[0].body["state"], param(&url, "state"));
    assert_eq!(
        requests[0].body["redirect_uri"],
        "https://platform.claude.com/oauth/code/callback"
    );
    assert_eq!(
        *selections.lock().unwrap(),
        [(
            "Select Anthropic login method:".to_owned(),
            vec![
                ("browser".to_owned(), "Browser login (default)".to_owned()),
                (
                    "copy_code".to_owned(),
                    "Copy code login (headless)".to_owned()
                ),
            ]
        )]
    );
    Ok(())
}

#[tokio::test]
async fn cancels_when_login_method_selection_is_cancelled() {
    let oauth = AnthropicOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn(|_: &HttpRequest| panic!("unexpected fetch"))),
    );
    let interaction = Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Cancelled, "Login cancelled")) })
        },
        notify: |_| {},
    };
    let error = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .err()
        .expect("login was cancelled");
    assert_eq!(error.message, "Login cancelled");
}

#[tokio::test]
async fn omits_scope_from_refresh_token_requests() -> TestResult {
    let requests = recorded();
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), {
        let requests = requests.clone();
        Arc::new(FetchFn(move |request: &HttpRequest| {
            requests.lock().unwrap().push(request.clone());
            json_response(
                200,
                json!({"access_token": "new-access-token", "refresh_token": "new-refresh-token", "expires_in": 3600}),
            )
        }))
    });
    let credential = oauth
        .refresh(
            &stored("old-access-token", "refresh-token"),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.access, "new-access-token");
    assert_eq!(credential.refresh, "new-refresh-token");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, TOKEN_URL);
    let body = requests[0]
        .body
        .as_object()
        .ok_or("body is not an object")?;
    assert_eq!(body["grant_type"], "refresh_token");
    assert!(body["client_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(body["refresh_token"], "refresh-token");
    assert!(!body.contains_key("scope"));
    Ok(())
}

#[tokio::test]
async fn login_resolves_through_the_manual_code_prompt_and_aborts_it_after_settling() -> TestResult
{
    let requests = recorded();
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), token_fetch(&requests));
    let events = events();
    let manual_signal: Arc<Mutex<Option<CancellationToken>>> = Arc::default();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let interaction = Interaction {
        prompt: {
            let manual_signal = manual_signal.clone();
            let prompts = prompts.clone();
            move |prompt, signal| -> AuthFuture<'static, String> {
                let kind = match prompt {
                    AuthPrompt::Select { .. } => "select",
                    AuthPrompt::ManualCode { .. } => "manual_code",
                    other => panic!("unexpected prompt: {other:?}"),
                };
                prompts.lock().unwrap().push(kind);
                if kind == "select" {
                    return Box::pin(async { Ok("browser".into()) });
                }
                *manual_signal.lock().unwrap() = Some(signal);
                Box::pin(async { Ok("the-code".into()) })
            }
        },
        notify: {
            let events = events.clone();
            move |event| events.lock().unwrap().push(event)
        },
    };
    let credential = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(credential.access, "access-token");
    assert!(auth_url(&events.lock().unwrap()).is_some());
    assert!(prompts.lock().unwrap().contains(&"manual_code"));
    let signal = manual_signal
        .lock()
        .unwrap()
        .take()
        .ok_or("no manual prompt")?;
    assert!(signal.is_cancelled());
    Ok(())
}

struct BrowserLogin {
    credential: OAuthCredential,
    redirect_uri: String,
    exchanged_code: String,
    exchanged_redirect_uri: String,
    page_status: u16,
    page_text: String,
}

async fn login_through_browser_callback() -> Result<BrowserLogin, Box<dyn Error>> {
    let requests = recorded();
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), token_fetch(&requests));
    let redirect = Arc::new(Mutex::new(String::new()));
    let page: PageSlot = Arc::default();
    let interaction = Interaction {
        prompt: |prompt, signal: CancellationToken| -> AuthFuture<'static, String> {
            if matches!(prompt, AuthPrompt::Select { .. }) {
                return Box::pin(async { Ok("browser".into()) });
            }
            Box::pin(async move {
                signal.cancelled().await;
                Err(AuthError::new(AuthErrorKind::Cancelled, "aborted"))
            })
        },
        notify: {
            let redirect = redirect.clone();
            let page = page.clone();
            move |event| {
                let AuthEvent::AuthUrl { url, .. } = event else {
                    return;
                };
                let url = Url::parse(&url).unwrap();
                let redirect_uri = param(&url, "redirect_uri");
                *redirect.lock().unwrap() = redirect_uri.clone();
                let mut callback = Url::parse(&redirect_uri).unwrap();
                callback.set_host(Some("127.0.0.1")).unwrap();
                callback
                    .query_pairs_mut()
                    .append_pair("code", "browser-code")
                    .append_pair("state", &param(&url, "state"));
                *page.lock().unwrap() =
                    Some(tokio::spawn(async move { get(callback.as_str()).await }));
            }
        },
    };
    let credential = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    let handle = page.lock().unwrap().take().ok_or("no callback request")?;
    let (page_status, page_text) = handle.await?;
    let requests = requests.lock().unwrap();
    let body: &Value = &requests[0].body;
    Ok(BrowserLogin {
        credential,
        redirect_uri: redirect.lock().unwrap().clone(),
        exchanged_code: body["code"].as_str().unwrap_or_default().into(),
        exchanged_redirect_uri: body["redirect_uri"].as_str().unwrap_or_default().into(),
        page_status,
        page_text,
    })
}

#[tokio::test]
async fn completes_login_through_the_browser_callback_and_shows_the_sign_in_page() -> TestResult {
    let login = login_through_browser_callback().await?;
    assert_eq!(login.credential.access, "access-token");
    assert_eq!(login.exchanged_code, "browser-code");
    assert_eq!(login.exchanged_redirect_uri, login.redirect_uri);
    assert_eq!(login.page_status, 200);
    assert!(login.page_text.contains("Signed in to Anthropic."));
    Ok(())
}

#[tokio::test]
async fn falls_back_to_a_free_callback_port_when_the_preferred_port_cannot_be_bound() -> TestResult
{
    let mut blocker = None;
    for _ in 0..100 {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", 53692)).await {
            blocker = Some(listener);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _blocker = blocker.ok_or("could not hold the preferred port")?;
    let login = login_through_browser_callback().await?;
    let redirect_uri = Url::parse(&login.redirect_uri)?;
    assert_eq!(redirect_uri.host_str(), Some("localhost"));
    assert_eq!(redirect_uri.path(), "/callback");
    assert_ne!(redirect_uri.port(), Some(53692));
    assert_eq!(login.credential.access, "access-token");
    assert_eq!(login.exchanged_redirect_uri, login.redirect_uri);
    assert_eq!(login.page_status, 200);
    Ok(())
}

fn copy_code_interaction(
    events: &Arc<Mutex<Vec<AuthEvent>>>,
    reply: impl Fn(&Url) -> String + Send + Sync + 'static,
) -> Interaction<
    impl Fn(AuthPrompt, CancellationToken) -> AuthFuture<'static, String> + Send + Sync + 'static,
    impl Fn(AuthEvent) + Send + Sync + 'static,
> {
    Interaction {
        prompt: {
            let events = events.clone();
            move |prompt, _| -> AuthFuture<'static, String> {
                match prompt {
                    AuthPrompt::Select { .. } => Box::pin(async { Ok("copy_code".into()) }),
                    AuthPrompt::ManualCode { .. } => {
                        let url = auth_url(&events.lock().unwrap()).expect("auth url");
                        let reply = reply(&url);
                        Box::pin(async move { Ok(reply) })
                    }
                    other => panic!("unexpected prompt: {other:?}"),
                }
            }
        },
        notify: {
            let events = events.clone();
            move |event| events.lock().unwrap().push(event)
        },
    }
}

#[tokio::test]
async fn sends_a_state_that_is_independent_of_the_pkce_verifier() -> TestResult {
    let requests = recorded();
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), token_fetch(&requests));
    let events = events();
    let interaction = copy_code_interaction(&events, |url| {
        format!("copied-code#{}", param(url, "state"))
    });
    oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    let url = auth_url(&events.lock().unwrap()).ok_or("missing auth url")?;
    let state = param(&url, "state");
    let requests = requests.lock().unwrap();
    let verifier = requests[0].body["code_verifier"]
        .as_str()
        .ok_or("missing verifier")?;
    assert!(!state.is_empty());
    assert_ne!(state, verifier);
    assert!(!url.as_str().contains(verifier));
    assert_eq!(requests[0].body["state"], state);
    Ok(())
}

#[tokio::test]
async fn rejects_a_pasted_code_whose_state_does_not_match() -> TestResult {
    let requests = recorded();
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), token_fetch(&requests));
    let events = events();
    let interaction = copy_code_interaction(&events, |_| "copied-code#another-state".into());
    let error = oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .err()
        .ok_or("login accepted a foreign state")?;
    assert_eq!(error.message, "OAuth state mismatch");
    assert!(requests.lock().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn preserves_token_exchange_and_refresh_messages_for_transport_failures() {
    struct FailingConnection(IoErrorKind, &'static str);

    impl Fetch for FailingConnection {
        fn fetch<'a>(
            &'a self,
            _: &'a HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
            Box::pin(async move {
                Err(StreamError::from_connection_cause(
                    IoError::new(self.0, self.1),
                    0,
                ))
            })
        }
    }

    for (kind, detail) in [
        (
            IoErrorKind::NotFound,
            "failed to lookup address information",
        ),
        (IoErrorKind::ConnectionRefused, "Connection refused"),
    ] {
        let oauth = AnthropicOAuth::new(
            Arc::new(EmptyAuthContext),
            Arc::new(FailingConnection(kind, detail)),
        );
        let events = events();
        let interaction = copy_code_interaction(&events, |_| "copied-code".into());
        let signal = CancellationToken::new();
        let exchange = oauth
            .login(&interaction, LoginOptions::default(), &signal)
            .await
            .err()
            .expect("failed token exchange");
        let refresh = oauth
            .refresh(&stored("old-access-token", "refresh-token"), &signal)
            .await
            .err()
            .expect("failed token refresh");

        let details =
            format!("Error: Connection error.: {detail}; cause=Error: Connection error.: {detail}");
        assert_eq!(
            exchange.to_string(),
            format!(
                "Token exchange request failed. url={TOKEN_URL}; redirect_uri=https://platform.claude.com/oauth/code/callback; response_type=authorization_code; details={details}"
            )
        );
        assert_eq!(
            refresh.to_string(),
            format!("Anthropic token refresh request failed. url={TOKEN_URL}; details={details}")
        );
    }
}

#[tokio::test]
async fn keeps_token_values_out_of_unparseable_token_response_errors() -> TestResult {
    let oauth = AnthropicOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn(|_: &HttpRequest| {
            response_with_headers(
                200,
                &[],
                r#"{"access_token":"leaked-access-value","refresh_token":"leaked-refresh-value""#,
            )
        })),
    );
    let error = oauth
        .refresh(
            &stored("old-access-token", "refresh-token"),
            &CancellationToken::new(),
        )
        .await
        .err()
        .ok_or("refresh accepted a broken response")?;
    assert!(!error.message.contains("leaked-"), "{}", error.message);
    assert!(error.message.contains("body_len="), "{}", error.message);
    Ok(())
}
