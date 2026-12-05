use crate::support;

use std::{
    error::Error,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use pixy_ai::auth::{
    oauth::callback_server::{
        CallbackOrManual, OAuthCallbackServer, OAuthCallbackServerOptions,
        start_oauth_callback_server, wait_for_callback_or_manual_input,
    },
    types::{AuthError, AuthErrorKind, AuthFuture, AuthPrompt, AuthResultValue},
};
use reqwest::{Client, Url};
use support::Interaction;
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

fn options() -> OAuthCallbackServerOptions {
    OAuthCallbackServerOptions {
        provider_name: "Example".into(),
        host: "127.0.0.1".into(),
        port: 0,
        path: "/callback".into(),
        redirect_host: None,
        state: Some("expected-state".into()),
        signal: CancellationToken::new(),
        timeout: None,
    }
}

async fn start(
    options: OAuthCallbackServerOptions,
) -> AuthResultValue<OAuthCallbackServer<String>> {
    start_oauth_callback_server(
        options,
        |code| async move { Ok(format!("completed:{code}")) },
    )
    .await
}

fn client() -> Result<Client, reqwest::Error> {
    Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(4))
        .build()
}

fn callback_url(
    server: &OAuthCallbackServer<String>,
    params: &[(&str, &str)],
) -> Result<Url, url::ParseError> {
    let mut url = Url::parse(&server.redirect_uri)?;
    url.query_pairs_mut().extend_pairs(params.iter().copied());
    Ok(url)
}

fn valid_url(server: &OAuthCallbackServer<String>, code: &str) -> Result<Url, url::ParseError> {
    callback_url(server, &[("code", code), ("state", "expected-state")])
}

async fn check_page(response: reqwest::Response, status: u16, fragments: &[&str]) -> TestResult {
    assert_eq!(response.status(), status);
    assert_eq!(
        response.headers()["content-type"],
        "text/html; charset=utf-8"
    );
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = response.text().await?;
    for fragment in fragments {
        assert!(body.contains(fragment), "missing fragment {fragment:?}");
    }
    Ok(())
}

#[tokio::test]
async fn ignores_stray_requests_and_resolves_with_completed_code() -> TestResult {
    let server = start(options()).await?;
    let redirect = Url::parse(&server.redirect_uri)?;
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    assert_eq!(redirect.scheme(), "http");
    assert_eq!(redirect.path(), "/callback");
    assert!(redirect.port().is_some());
    let client = client()?;

    let wrong_path = client.get(redirect.join("/other")?).send().await?;
    assert_eq!(wrong_path.status(), 404);
    let wrong_state = client
        .get(callback_url(&server, &[("code", "c"), ("state", "other")])?)
        .send()
        .await?;
    check_page(wrong_state, 400, &["State mismatch."]).await?;
    assert_eq!(
        client.post(valid_url(&server, "c")?).send().await?.status(),
        404
    );
    let missing_code = client
        .get(callback_url(&server, &[("state", "expected-state")])?)
        .send()
        .await?;
    assert_eq!(missing_code.status(), 400);

    let success = client.get(valid_url(&server, "the-code")?).send().await?;
    check_page(
        success,
        200,
        &[
            "Authentication successful",
            "Signed in to Example.",
            "fill=\"#F09082\"",
            "fill=\"#4D9ABF\"",
            "fill=\"#F1BE58\"",
        ],
    )
    .await?;
    assert_eq!(server.wait().await?.as_deref(), Some("completed:the-code"));
    Ok(())
}

#[tokio::test]
async fn uses_redirect_host_and_does_not_require_unspecified_state() -> TestResult {
    let server = start(OAuthCallbackServerOptions {
        redirect_host: Some("localhost".into()),
        state: None,
        ..options()
    })
    .await?;
    let redirect = Url::parse(&server.redirect_uri)?;
    assert_eq!(redirect.host_str(), Some("localhost"));
    assert_eq!(redirect.path(), "/callback");
    assert!(redirect.port().is_some());
    assert_eq!(
        client()?
            .get(callback_url(&server, &[("code", "no-state")])?)
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(server.wait().await?.as_deref(), Some("completed:no-state"));
    Ok(())
}

#[tokio::test]
async fn shows_completion_failures_and_rejects_wait() -> TestResult {
    let server = start_oauth_callback_server::<String, _, _>(options(), |_| async {
        Err(AuthError::new(
            AuthErrorKind::OAuth,
            "token exchange failed",
        ))
    })
    .await?;
    check_page(
        client()?.get(valid_url(&server, "c")?).send().await?,
        502,
        &["Example sign-in failed.", "token exchange failed"],
    )
    .await?;
    assert_eq!(
        server.wait().await.unwrap_err().message,
        "token exchange failed"
    );
    Ok(())
}

#[tokio::test]
async fn rejects_wait_when_provider_redirects_with_error() -> TestResult {
    let server = start(options()).await?;
    let url = callback_url(
        &server,
        &[
            ("error", "access_denied"),
            ("error_description", "User denied access"),
            ("state", "expected-state"),
        ],
    )?;
    check_page(
        client()?.get(url).send().await?,
        400,
        &["User denied access"],
    )
    .await?;
    assert_eq!(
        server.wait().await.unwrap_err().message,
        "Example authorization failed: User denied access"
    );
    Ok(())
}

#[tokio::test]
async fn completes_only_the_first_callback() -> TestResult {
    let began = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let server = start_oauth_callback_server(options(), {
        let began = began.clone();
        let finish = finish.clone();
        move |_| {
            let began = began.clone();
            let finish = finish.clone();
            async move {
                began.notify_one();
                finish.notified().await;
                Ok("done".to_owned())
            }
        }
    })
    .await?;
    let url = valid_url(&server, "c")?;
    let client = client()?;
    let first = tokio::spawn(client.get(url.clone()).send());
    timeout(Duration::from_secs(4), began.notified()).await?;
    assert_eq!(client.get(url).send().await?.status(), 409);
    server.cancel();
    finish.notify_one();
    assert_eq!(first.await??.status(), 200);
    assert_eq!(server.wait().await?.as_deref(), Some("done"));
    Ok(())
}

#[tokio::test]
async fn resolves_with_none_after_cancel() -> TestResult {
    let server = start(options()).await?;
    server.cancel();
    assert!(server.wait().await?.is_none());
    assert_eq!(
        client()?
            .get(valid_url(&server, "c")?)
            .send()
            .await?
            .status(),
        409
    );
    Ok(())
}

#[tokio::test]
async fn rejects_wait_on_abort_and_timeout() -> TestResult {
    let signal = CancellationToken::new();
    signal.cancel();
    let Err(error) = start(OAuthCallbackServerOptions {
        signal,
        ..options()
    })
    .await
    else {
        panic!("an already cancelled callback server started");
    };
    assert_eq!(error.message, "Login cancelled");

    let signal = CancellationToken::new();
    let server = start(OAuthCallbackServerOptions {
        signal: signal.clone(),
        ..options()
    })
    .await?;
    signal.cancel();
    assert_eq!(server.wait().await.unwrap_err().message, "Login cancelled");

    let timed_out = start(OAuthCallbackServerOptions {
        timeout: Some(Duration::from_millis(10)),
        ..options()
    })
    .await?;
    assert_eq!(
        timed_out.wait().await.unwrap_err().message,
        "Example sign-in timed out"
    );
    Ok(())
}

#[tokio::test]
async fn fails_when_requested_port_is_taken() -> TestResult {
    let blocker = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = blocker.local_addr()?.port();
    let Err(error) = start(OAuthCallbackServerOptions { port, ..options() }).await else {
        panic!("callback server accepted an occupied port");
    };
    let cause = error
        .source()
        .and_then(|error| error.downcast_ref::<io::Error>());
    assert_eq!(cause.map(io::Error::kind), Some(io::ErrorKind::AddrInUse));
    Ok(())
}

#[tokio::test]
async fn closes_unused_connection_before_later_login_on_same_port() -> TestResult {
    let first = start(OAuthCallbackServerOptions {
        state: Some("state-1".into()),
        ..options()
    })
    .await?;
    let port = Url::parse(&first.redirect_uri)?
        .port()
        .ok_or("missing port")?;
    let mut spare = TcpStream::connect(("127.0.0.1", port)).await?;
    let client = client()?;
    let wait = async {
        let result = first.wait().await;
        first.close();
        result
    };
    let request = client
        .get(callback_url(
            &first,
            &[("code", "first"), ("state", "state-1")],
        )?)
        .send();
    let (wait, response) = tokio::join!(wait, request);
    check_page(response?, 200, &["Signed in to Example."]).await?;
    assert_eq!(wait?.as_deref(), Some("completed:first"));
    let read = timeout(Duration::from_secs(2), spare.read(&mut [0])).await?;
    assert!(
        matches!(read, Ok(0))
            || read.is_err_and(|error| error.kind() == io::ErrorKind::ConnectionReset)
    );

    let second = start(OAuthCallbackServerOptions {
        port,
        state: Some("state-2".into()),
        ..options()
    })
    .await?;
    assert_eq!(
        client
            .get(callback_url(
                &second,
                &[("code", "second"), ("state", "state-2")]
            )?)
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(second.wait().await?.as_deref(), Some("completed:second"));
    Ok(())
}

#[tokio::test]
async fn returns_browser_callback_and_aborts_manual_prompt() -> TestResult {
    let server = start_oauth_callback_server(
        OAuthCallbackServerOptions {
            state: None,
            ..options()
        },
        |code| async { Ok(code) },
    )
    .await?;
    let manual_signal = Mutex::new(None);
    let interaction = Interaction {
        prompt: |prompt: AuthPrompt, signal| -> AuthFuture<'static, String> {
            assert!(matches!(prompt, AuthPrompt::ManualCode { .. }));
            *manual_signal.lock().unwrap() = Some(signal);
            Box::pin(std::future::pending())
        },
        notify: |_| {},
    };
    let signal = CancellationToken::new();
    let wait = wait_for_callback_or_manual_input(
        &interaction,
        Some(&server),
        "paste",
        &server.redirect_uri,
        &signal,
    );
    let client = client()?;
    let request = client
        .get(callback_url(&server, &[("code", "from-browser")])?)
        .send();
    let (result, response) = tokio::join!(wait, request);
    assert_eq!(response?.status(), 200);
    assert_eq!(result?, CallbackOrManual::Callback("from-browser".into()));
    assert!(
        manual_signal
            .into_inner()?
            .is_some_and(|signal: CancellationToken| signal.is_cancelled())
    );
    Ok(())
}

async fn expect_pasted(server: Option<&OAuthCallbackServer<String>>) -> TestResult {
    let interaction = Interaction {
        prompt: |prompt, _| -> AuthFuture<'static, String> {
            assert!(matches!(prompt, AuthPrompt::ManualCode { .. }));
            Box::pin(async { Ok("pasted".into()) })
        },
        notify: |_| {},
    };
    let redirect = server.map_or("http://localhost/callback", |server| &server.redirect_uri);
    let result = wait_for_callback_or_manual_input(
        &interaction,
        server,
        "paste",
        redirect,
        &CancellationToken::new(),
    )
    .await?;
    assert_eq!(result, CallbackOrManual::Manual("pasted".into()));
    Ok(())
}

#[tokio::test]
async fn returns_pasted_input_and_stops_waiting_for_browser() -> TestResult {
    let server = start(options()).await?;
    expect_pasted(Some(&server)).await?;
    assert!(server.wait().await?.is_none());
    Ok(())
}

#[tokio::test]
async fn uses_only_manual_prompt_without_callback_server() -> TestResult {
    expect_pasted(None).await
}

#[tokio::test]
async fn propagates_manual_prompt_failures() -> TestResult {
    let server = start(options()).await?;
    let interaction = Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Cancelled, "prompt cancelled")) })
        },
        notify: |_| {},
    };
    let error = wait_for_callback_or_manual_input(
        &interaction,
        Some(&server),
        "paste",
        &server.redirect_uri,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.message, "prompt cancelled");
    Ok(())
}

#[tokio::test]
async fn shutdown_releases_the_listening_port_before_returning() -> TestResult {
    let first = start(options()).await?;
    let port = Url::parse(&first.redirect_uri)?
        .port()
        .ok_or("missing port")?;
    first.shutdown().await;
    let second = start(OAuthCallbackServerOptions { port, ..options() }).await?;
    assert_eq!(
        Url::parse(&second.redirect_uri)?.port(),
        Some(port),
        "the same port must be bindable right after shutdown"
    );
    Ok(())
}
