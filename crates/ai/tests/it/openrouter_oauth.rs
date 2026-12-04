use crate::{fetch::FetchFn, oauth_support::*, support::Interaction};

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::future::BoxFuture;
use pixy_ai::{
    auth::{
        context::{EmptyAuthContext, EnvContext},
        oauth::openrouter::OpenRouterOAuth,
        types::{
            AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthPrompt,
            AuthResultValue, LoginOptions, OAuthAuth, OAuthCredential,
        },
    },
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use url::Url;

type TestResult = Result<(), Box<dyn Error>>;

const TOKEN_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn cancelled() -> AuthError {
    AuthError::new(AuthErrorKind::Cancelled, "Login cancelled")
}

fn callback_url(authorize: &Url) -> Url {
    let value = authorize
        .query_pairs()
        .find(|(key, _)| key == "callback_url")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    Url::parse(&value).unwrap()
}

fn mock(
    requests: &Recorded,
    reply: impl Fn() -> HttpResponse + Send + Sync + 'static,
) -> Arc<dyn Fetch> {
    let requests = requests.clone();
    Arc::new(FetchFn(move |request: &HttpRequest| {
        assert_eq!(request.url, TOKEN_URL);
        requests.lock().unwrap().push(request.clone());
        reply()
    }))
}

fn pending_prompt_recording(
    signal_slot: Arc<Mutex<Option<CancellationToken>>>,
) -> impl Fn(AuthPrompt, CancellationToken) -> AuthFuture<'static, String> + Send + Sync {
    move |_, signal| {
        *signal_slot.lock().unwrap() = Some(signal.clone());
        Box::pin(async move {
            signal.cancelled().await;
            Err(cancelled())
        })
    }
}

struct Run {
    result: AuthResultValue<OAuthCredential>,
    authorize: Option<Url>,
    page: Option<(u16, String)>,
}

async fn login_with_callback(
    oauth: &OpenRouterOAuth,
    signal: &CancellationToken,
    callback_query: &'static [(&'static str, &'static str)],
    prompt: impl Fn(AuthPrompt, CancellationToken) -> AuthFuture<'static, String> + Send + Sync,
) -> Run {
    let authorize: Arc<Mutex<Option<Url>>> = Arc::default();
    let page: PageSlot = Arc::default();
    let interaction = Interaction {
        prompt,
        notify: {
            let authorize = authorize.clone();
            let page = page.clone();
            move |event| {
                let AuthEvent::AuthUrl { url, .. } = event else {
                    return;
                };
                let url = Url::parse(&url).unwrap();
                if !callback_query.is_empty() {
                    let mut callback = callback_url(&url);
                    callback
                        .query_pairs_mut()
                        .extend_pairs(callback_query.iter().copied());
                    *page.lock().unwrap() =
                        Some(tokio::spawn(async move { get(callback.as_str()).await }));
                }
                *authorize.lock().unwrap() = Some(url);
            }
        },
    };
    let result = oauth
        .login(&interaction, LoginOptions::default(), signal)
        .await;
    let handle = page.lock().unwrap().take();
    let page = match handle {
        Some(handle) => Some(handle.await.unwrap()),
        None => None,
    };
    let authorize = authorize.lock().unwrap().clone();
    Run {
        result,
        authorize,
        page,
    }
}

fn permanent(key: &str) -> Value {
    json!({"key": key})
}

#[tokio::test]
async fn runs_pkce_on_a_one_shot_loopback_callback_and_exchanges_the_code_for_a_permanent_api_key()
-> TestResult {
    let requests = recorded();
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&requests, || json_response(200, permanent("sk-or-test"))),
    );
    let manual_signal: Arc<Mutex<Option<CancellationToken>>> = Arc::default();
    let run = login_with_callback(
        &oauth,
        &CancellationToken::new(),
        &[("code", "authorization-code")],
        pending_prompt_recording(manual_signal.clone()),
    )
    .await;
    let credential = run.result?;
    assert_eq!(credential.access, "sk-or-test");
    assert_eq!(credential.refresh, "");
    assert_eq!(credential.expires, MAX_SAFE_INTEGER);
    assert!(credential.extra.is_empty());
    assert_eq!(run.page.ok_or("no callback page")?.0, 200);
    let signal: CancellationToken = manual_signal.lock().unwrap().take().ok_or("no prompt")?;
    assert!(signal.is_cancelled());
    let authorize = run.authorize.ok_or("no auth url")?;
    assert_eq!(
        authorize.origin().ascii_serialization(),
        "https://openrouter.ai"
    );
    assert_eq!(authorize.path(), "/auth");
    let param = |name: &str| {
        authorize
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    assert_eq!(param("code_challenge_method").as_deref(), Some("S256"));
    let callback = callback_url(&authorize);
    assert_eq!(callback.host_str(), Some("127.0.0.1"));
    let path = callback.path();
    assert!(
        path.strip_prefix("/oauth/callback/").is_some_and(
            |id| !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        ),
        "{path}"
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body = &requests[0].body;
    assert_eq!(body["code"], "authorization-code");
    assert_eq!(body["code_challenge_method"], "S256");
    let verifier = body["code_verifier"].as_str().ok_or("no verifier")?;
    assert_eq!(
        param("code_challenge").as_deref(),
        Some(
            URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes()))
                .as_str()
        )
    );
    Ok(())
}

#[tokio::test]
async fn reports_token_exchange_failures_through_both_the_callback_page_and_login() {
    let requests = recorded();
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&requests, || {
            json_response(403, json!({"error": {"message": "invalid code"}}))
        }),
    );
    let run = login_with_callback(
        &oauth,
        &CancellationToken::new(),
        &[("code", "bad-code")],
        pending_prompt_recording(Arc::default()),
    )
    .await;
    assert_eq!(
        run.result.err().expect("login should fail").message,
        "OpenRouter OAuth key exchange failed (HTTP 403)"
    );
    assert_eq!(run.page.expect("callback page").0, 502);
}

struct Gate {
    began: Notify,
    release: Notify,
    count: AtomicUsize,
}

impl Fetch for Gate {
    fn fetch<'a>(&'a self, _: &'a HttpRequest) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            self.count.fetch_add(1, Ordering::SeqCst);
            self.began.notify_one();
            self.release.notified().await;
            Ok(json_response(200, permanent("sk-or-test")))
        })
    }
}

#[tokio::test]
async fn allows_only_one_token_exchange_for_a_callback() -> TestResult {
    let gate = Arc::new(Gate {
        began: Notify::new(),
        release: Notify::new(),
        count: AtomicUsize::new(0),
    });
    let oauth = OpenRouterOAuth::new(Arc::new(EmptyAuthContext), gate.clone());
    let callback: Arc<Mutex<Option<Url>>> = Arc::default();
    let first_page: PageSlot = Arc::default();
    let interaction = Interaction {
        prompt: pending_prompt_recording(Arc::default()),
        notify: {
            let callback = callback.clone();
            let first_page = first_page.clone();
            move |event| {
                let AuthEvent::AuthUrl { url, .. } = event else {
                    return;
                };
                let mut target = callback_url(&Url::parse(&url).unwrap());
                target
                    .query_pairs_mut()
                    .append_pair("code", "authorization-code");
                *callback.lock().unwrap() = Some(target.clone());
                *first_page.lock().unwrap() =
                    Some(tokio::spawn(async move { get(target.as_str()).await }));
            }
        },
    };
    let signal = CancellationToken::new();
    let login = oauth.login(&interaction, LoginOptions::default(), &signal);
    let probe = async {
        gate.began.notified().await;
        let target = callback.lock().unwrap().clone().expect("callback url");
        let (status, _) = get(target.as_str()).await;
        assert_eq!(status, 409);
        assert_eq!(gate.count.load(Ordering::SeqCst), 1);
        gate.release.notify_one();
    };
    let (result, ()) = tokio::join!(login, probe);
    assert_eq!(result?.access, "sk-or-test");
    let handle = first_page
        .lock()
        .unwrap()
        .take()
        .ok_or("no first callback")?;
    assert_eq!(handle.await?.0, 200);
    Ok(())
}

#[tokio::test]
async fn rejects_a_successful_response_that_does_not_contain_a_key() {
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&recorded(), || {
            json_response(200, json!({"user_id": "user-1"}))
        }),
    );
    let run = login_with_callback(
        &oauth,
        &CancellationToken::new(),
        &[("code", "code-without-key")],
        pending_prompt_recording(Arc::default()),
    )
    .await;
    assert_eq!(
        run.result.err().expect("login should fail").message,
        "OpenRouter OAuth response carries no \"key\""
    );
    assert_eq!(run.page.expect("callback page").0, 502);
}

#[tokio::test]
async fn mints_a_key_from_a_pasted_redirect_url_when_the_loopback_callback_never_arrives()
-> TestResult {
    let requests = recorded();
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&requests, || json_response(200, permanent("sk-or-manual"))),
    );
    let latest: Arc<Mutex<Option<String>>> = Arc::default();
    let events = latest.clone();
    let interaction = Interaction {
        prompt: {
            let latest = latest.clone();
            move |prompt, _| -> AuthFuture<'static, String> {
                assert!(matches!(prompt, AuthPrompt::ManualCode { .. }));
                let callback = latest.lock().unwrap().clone().expect("callback url");
                Box::pin(async move { Ok(format!("{callback}?code=manual-code")) })
            }
        },
        notify: move |event| {
            if let AuthEvent::AuthUrl { url, .. } = event {
                *events.lock().unwrap() =
                    Some(callback_url(&Url::parse(&url).unwrap()).to_string());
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
    assert_eq!(credential.access, "sk-or-manual");
    assert_eq!(credential.expires, MAX_SAFE_INTEGER);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["code"], "manual-code");
    assert_eq!(requests[0].body["code_challenge_method"], "S256");
    Ok(())
}

async fn login_with_manual_input(
    input: &'static str,
    requests: &Recorded,
) -> AuthResultValue<OAuthCredential> {
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(requests, || json_response(200, permanent("sk-or-manual"))),
    );
    let interaction = Interaction {
        prompt: move |_, _| -> AuthFuture<'static, String> {
            Box::pin(async move { Ok(input.into()) })
        },
        notify: |_| {},
    };
    oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn accepts_a_bare_authorization_code_from_the_manual_prompt() -> TestResult {
    let requests = recorded();
    let credential = login_with_manual_input("  manual-code  ", &requests).await?;
    assert_eq!(credential.access, "sk-or-manual");
    assert_eq!(requests.lock().unwrap()[0].body["code"], "manual-code");
    Ok(())
}

#[tokio::test]
async fn rejects_empty_manual_input_without_exchanging_a_code() {
    let requests = recorded();
    let error = login_with_manual_input("   ", &requests)
        .await
        .err()
        .expect("login should fail");
    assert_eq!(error.message, "Missing authorization code");
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fails_login_when_the_manual_prompt_is_cancelled() {
    let requests = recorded();
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&requests, || {
            json_response(200, permanent("sk-or-unexpected"))
        }),
    );
    let interaction = Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Err(cancelled()) }) },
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
        .expect("login should fail");
    assert_eq!(error.message, "Login cancelled");
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn closes_the_pending_callback_when_login_is_cancelled() -> TestResult {
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&recorded(), || panic!("unexpected exchange")),
    );
    let signal = CancellationToken::new();
    let callback: Arc<Mutex<Option<Url>>> = Arc::default();
    let interaction = Interaction {
        prompt: pending_prompt_recording(Arc::default()),
        notify: {
            let callback = callback.clone();
            let signal = signal.clone();
            move |event| {
                if let AuthEvent::AuthUrl { url, .. } = event {
                    *callback.lock().unwrap() = Some(callback_url(&Url::parse(&url).unwrap()));
                    signal.cancel();
                }
            }
        },
    };
    let error = oauth
        .login(&interaction, LoginOptions::default(), &signal)
        .await
        .err()
        .expect("login should be cancelled");
    assert_eq!(error.message, "Login cancelled");
    let url = callback.lock().unwrap().clone().ok_or("no callback url")?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let mut refused = false;
    for _ in 0..100 {
        if client.get(url.as_str()).send().await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        refused,
        "the callback server kept listening after cancellation"
    );
    Ok(())
}

#[tokio::test]
async fn rejects_before_opening_a_callback_server_when_login_is_already_cancelled() {
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&recorded(), || panic!("unexpected exchange")),
    );
    let interaction = Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok(String::new()) }) },
        notify: |_| panic!("Cancelled login must not emit events"),
    };
    let signal = CancellationToken::new();
    signal.cancel();
    let error = oauth
        .login(&interaction, LoginOptions::default(), &signal)
        .await
        .err()
        .expect("login should be cancelled");
    assert_eq!(error.message, "Login cancelled");
}

#[tokio::test]
async fn uses_the_configured_oauth_callback_host() {
    let context: Arc<dyn AuthContext> = Arc::new(EnvContext::new(
        |name: &str| (name == pixy_identity::ENV_OAUTH_CALLBACK_HOST).then(|| "localhost".into()),
        None,
    ));
    let oauth = OpenRouterOAuth::new(context, mock(&recorded(), || panic!("unexpected exchange")));
    let signal = CancellationToken::new();
    let callback: Arc<Mutex<Option<Url>>> = Arc::default();
    let interaction = Interaction {
        prompt: pending_prompt_recording(Arc::default()),
        notify: {
            let callback = callback.clone();
            let signal = signal.clone();
            move |event| {
                if let AuthEvent::AuthUrl { url, .. } = event {
                    *callback.lock().unwrap() = Some(callback_url(&Url::parse(&url).unwrap()));
                    signal.cancel();
                }
            }
        },
    };
    let error = oauth
        .login(&interaction, LoginOptions::default(), &signal)
        .await
        .err()
        .expect("login should be cancelled");
    assert_eq!(error.message, "Login cancelled");
    assert_eq!(
        callback
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|url| url.host_str().map(str::to_owned)),
        Some("localhost".into())
    );
}

#[tokio::test]
async fn keeps_the_permanent_credential_on_refresh_and_derives_the_api_key() -> TestResult {
    let oauth = OpenRouterOAuth::new(
        Arc::new(EmptyAuthContext),
        mock(&recorded(), || panic!("unexpected request")),
    );
    let credential = OAuthCredential {
        access: "token".into(),
        refresh: String::new(),
        expires: MAX_SAFE_INTEGER,
        extra: Default::default(),
    };
    assert!(!oauth.is_subscription());
    assert_eq!(oauth.login_label(), Some("Sign in with OpenRouter"));
    assert_eq!(
        oauth.to_auth(&credential).await?.api_key.as_deref(),
        Some("token")
    );
    assert!(
        oauth
            .refresh(&credential, &CancellationToken::new())
            .await?
            == credential
    );
    Ok(())
}

#[test]
fn the_provider_exposes_oauth_alongside_api_key_auth() {
    let provider = pixy_ai::providers::openrouter::openrouter_provider(Arc::new(EmptyAuthContext));
    let auth = provider.auth();
    assert!(auth.api_key.is_some());
    let oauth = auth.oauth.as_ref().expect("oauth");
    assert_eq!(oauth.login_label(), Some("Sign in with OpenRouter"));
}

#[tokio::test]
async fn resolves_the_same_stored_oauth_key_for_chat_and_image_models() {
    use pixy_ai::{
        auth::resolve::AuthResolutionOverrides,
        auth::{
            credential_store::InMemoryCredentialStore,
            types::{Credential, OAuthCredential},
        },
        models::{CreateModelsOptions, create_models},
        types::{AnyModel, ModelType},
    };

    let store = InMemoryCredentialStore::new(
        [(
            "openrouter".to_owned(),
            Credential::OAuth(OAuthCredential {
                access: "sk-or-stored".into(),
                refresh: String::new(),
                expires: MAX_SAFE_INTEGER,
                extra: Default::default(),
            }),
        )]
        .into_iter()
        .collect(),
    );
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(Arc::new(store)),
        ..Default::default()
    });
    models.set_provider(pixy_ai::providers::openrouter::openrouter_provider(
        Arc::new(EmptyAuthContext),
    ));
    let chat = models
        .get_models(Some("openrouter"))
        .into_iter()
        .next()
        .map(AnyModel::Chat)
        .expect("chat model");
    let image = models
        .get_models_of_type(ModelType::Image, Some("openrouter"))
        .into_iter()
        .next()
        .expect("image model");
    for model in [chat, image] {
        let auth = models
            .get_model_auth(&model, AuthResolutionOverrides::default())
            .await
            .expect("auth")
            .expect("resolved");
        assert_eq!(auth.auth.api_key.as_deref(), Some("sk-or-stored"));
    }
}
