use crate::fetch;

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use fetch::{FetchFn, response};
use futures::future::BoxFuture;
use pixy_ai::{
    api::{
        openai_codex_responses::{self, OpenAICodexResponsesOptions},
        openai_completions::{self, OpenAICompletionsOptions},
        openai_responses::{self, OpenAIResponsesOptions},
    },
    auth::{
        context::{EmptyAuthContext, EnvContext},
        credential_store::InMemoryCredentialStore,
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::{
            anthropic::AnthropicOAuth, github_copilot::GitHubCopilotOAuth,
            kimi_coding::KimiCodingOAuth, openai_chatgpt::OpenAIChatGPTOAuth,
            openai_codex::OpenAICodexOAuth, openrouter::OpenRouterOAuth, xai::XaiOAuth,
        },
        resolve::AuthResolutionOverrides,
        types::{
            ApiKeyCredential, AuthErrorKind, AuthOperationOptions, AuthType, Credential,
            CredentialStore, OAuthAuth, OAuthCredential, ProviderAuth,
        },
    },
    models::Models,
    types::{
        Model, ProviderEnv, SimpleStreamOptions, StreamError, StreamOptions, TranscriptContext,
    },
    utils::http::{Fetch, HttpRequest, HttpResponse},
};
use reqwest::Url;
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

fn oauth_credential(access: &str, expires: f64) -> OAuthCredential {
    OAuthCredential {
        access: access.into(),
        refresh: "old-refresh".into(),
        expires,
        extra: Default::default(),
    }
}

fn access_token() -> String {
    let payload = STANDARD_NO_PAD
        .encode(b"{\"https://api.openai.com/auth\":{\"chatgpt_account_id\":\"acct-rust\"}}");
    format!("a.{payload}.c")
}

#[tokio::test]
async fn codex_to_auth_derives_api_key_from_access_token() -> TestResult {
    let oauth = OpenAICodexOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn(|_: &HttpRequest| panic!("to_auth made a request"))),
        Arc::new(|_: &Url| panic!("to_auth opened the browser")),
    );
    assert!(oauth.is_subscription());
    let auth = oauth.to_auth(&oauth_credential("token", 0.0)).await?;
    assert_eq!(auth.api_key.as_deref(), Some("token"));
    assert!(auth.headers.is_empty() && auth.base_url.is_none());
    Ok(())
}

#[tokio::test]
async fn models_use_session_credentials_and_env_overrides_in_order() -> TestResult {
    let store_a = Arc::new(InMemoryCredentialStore::default());
    let context_a = Arc::new(EnvContext::new(
        |name: &str| (name == "OPENAI_API_KEY").then(|| "env-a".into()),
        None,
    ));
    let context_b = Arc::new(EnvContext::new(
        |name: &str| (name == "OPENAI_API_KEY").then(|| "env-b".into()),
        None,
    ));
    let a = Models::new(store_a.clone(), context_a);
    let b = Models::new(Arc::new(InMemoryCredentialStore::default()), context_b);

    let env = ProviderEnv::from([("OPENAI_API_KEY".into(), "request-env".into())]);
    let result = a
        .get_auth(
            "openai",
            AuthResolutionOverrides {
                env: Some(&env),
                ..Default::default()
            },
        )
        .await?
        .ok_or("missing scoped key")?;
    assert_eq!(result.auth.api_key.as_deref(), Some("request-env"));
    assert_eq!(result.source.as_deref(), Some("OPENAI_API_KEY"));

    store_a
        .modify(
            "openai",
            Box::new(|_| {
                Box::pin(async {
                    Ok(Some(Credential::ApiKey(ApiKeyCredential {
                        key: Some("stored-a".into()),
                        env: Some(ProviderEnv::from([
                            ("OPENAI_API_KEY".into(), "stored-env".into()),
                            ("OTHER".into(), "keep".into()),
                        ])),
                    })))
                })
            }),
            AuthOperationOptions::default(),
        )
        .await?;
    let result = a
        .get_auth(
            "openai",
            AuthResolutionOverrides {
                env: Some(&env),
                ..Default::default()
            },
        )
        .await?
        .ok_or("missing stored key")?;
    assert_eq!(result.auth.api_key.as_deref(), Some("stored-a"));
    assert_eq!(result.source.as_deref(), Some("stored credential"));
    assert_eq!(
        result.env.ok_or("missing merged env")?,
        ProviderEnv::from([
            ("OPENAI_API_KEY".into(), "request-env".into()),
            ("OTHER".into(), "keep".into()),
        ])
    );
    let result = a
        .get_auth(
            "openai",
            AuthResolutionOverrides {
                api_key: Some("request-key"),
                ..Default::default()
            },
        )
        .await?
        .ok_or("missing explicit key")?;
    assert_eq!(result.auth.api_key.as_deref(), Some("request-key"));

    let entries = store_a.list(AuthOperationOptions::default()).await?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].provider_id, "openai");
    assert_eq!(entries[0].auth_type, AuthType::ApiKey);
    let result = b
        .get_auth("openai", AuthResolutionOverrides::default())
        .await?
        .ok_or("missing second session key")?;
    assert_eq!(result.auth.api_key.as_deref(), Some("env-b"));
    a.logout("openai", AuthOperationOptions::default()).await?;
    let result = a
        .get_auth("openai", AuthResolutionOverrides::default())
        .await?
        .ok_or("missing first session key")?;
    assert_eq!(result.auth.api_key.as_deref(), Some("env-a"));
    Ok(())
}

struct ControlledRefresh {
    count: AtomicUsize,
    began: Notify,
    release: Notify,
}

impl Fetch for ControlledRefresh {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            self.count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(request.url, "https://auth.openai.com/oauth/token");
            let form: std::collections::HashMap<_, _> =
                url::form_urlencoded::parse(request.body_bytes.as_deref().unwrap()).collect();
            assert_eq!(form["grant_type"], "refresh_token");
            assert_eq!(form["refresh_token"], "old-refresh");
            self.began.notify_one();
            self.release.notified().await;
            Ok(response(
                200,
                json!({
                    "access_token": access_token(), "refresh_token": "rotated", "expires_in": 3600,
                })
                .to_string(),
            ))
        })
    }
}

#[tokio::test]
async fn cancellation_during_refresh_keeps_rotated_token_for_other_requests() -> TestResult {
    let store = Arc::new(InMemoryCredentialStore::new(
        [(
            "openai-codex".into(),
            Credential::OAuth(oauth_credential("expired", 0.0)),
        )]
        .into(),
    ));
    let context = Arc::new(EmptyAuthContext);
    let mock = Arc::new(ControlledRefresh {
        count: AtomicUsize::new(0),
        began: Notify::new(),
        release: Notify::new(),
    });
    let codex = Arc::new(OpenAICodexOAuth::new(
        context.clone(),
        mock.clone(),
        Arc::new(|_: &Url| {}),
    ));
    let mut models = Models::new(store.clone(), context);
    models.set_provider_auth(
        "openai-codex",
        ProviderAuth {
            oauth: Some(codex),
            api_key: None,
        },
    );

    let signal = CancellationToken::new();
    let first = models.get_auth(
        "openai-codex",
        AuthResolutionOverrides {
            signal: Some(&signal),
            ..Default::default()
        },
    );
    let cancel = async {
        mock.began.notified().await;
        signal.cancel();
    };
    let (first, ()) = tokio::join!(first, cancel);
    let error = first
        .err()
        .ok_or("the original caller did not return on cancellation")?;
    assert_eq!(error.kind, AuthErrorKind::Cancelled);

    let resolve = || models.get_auth("openai-codex", AuthResolutionOverrides::default());
    mock.release.notify_one();
    let (second, third) = tokio::join!(resolve(), resolve());
    for result in [second?, third?] {
        let result = result.ok_or("missing auth after token rotation")?;
        assert_eq!(result.source.as_deref(), Some("OAuth"));
        assert_eq!(
            result.auth.api_key.as_deref(),
            Some(access_token().as_str())
        );
    }
    assert_eq!(mock.count.load(Ordering::SeqCst), 1);
    let Some(Credential::OAuth(stored)) = store
        .read("openai-codex", AuthOperationOptions::default())
        .await?
    else {
        return Err("missing refreshed credential".into());
    };
    assert_eq!(stored.refresh, "rotated");
    assert_eq!(stored.extra["accountId"], "acct-rust");
    Ok(())
}

#[tokio::test]
async fn does_not_fall_back_to_env_after_oauth_refresh_failure() -> TestResult {
    let store = Arc::new(InMemoryCredentialStore::new(
        [(
            "custom".into(),
            Credential::OAuth(oauth_credential("expired", 0.0)),
        )]
        .into(),
    ));
    let context = Arc::new(EnvContext::new(
        |name: &str| (name == "API_KEY").then(|| "fallback".into()),
        None,
    ));
    let oauth = Arc::new(OpenAICodexOAuth::new(
        context.clone(),
        Arc::new(FetchFn(|_: &HttpRequest| {
            response(400, r#"{"error":"invalid_grant"}"#)
        })),
        Arc::new(|_: &Url| {}),
    ));
    let mut models = Models::new(store.clone(), context);
    models.set_provider_auth(
        "custom",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth("API key", &["API_KEY"]))),
            oauth: Some(oauth),
        },
    );
    let error = models
        .get_auth("custom", AuthResolutionOverrides::default())
        .await
        .err()
        .ok_or("OAuth refresh should fail")?;
    assert_eq!(error.kind, AuthErrorKind::OAuth);
    assert!(
        error
            .message
            .starts_with("OAuth refresh failed for custom: ")
    );
    assert!(error.message.contains("invalid_grant"));
    assert!(
        error
            .source()
            .is_some_and(|cause| cause.to_string().contains("invalid_grant"))
    );
    let Some(Credential::OAuth(stored)) = store
        .read("custom", AuthOperationOptions::default())
        .await?
    else {
        return Err("refresh lost the existing credential".into());
    };
    assert_eq!(stored.refresh, "old-refresh");
    Ok(())
}

fn model(api: &str, provider: &str) -> Result<Arc<Model>, serde_json::Error> {
    serde_json::from_value(json!({
        "id": "test", "name": "Test", "api": api, "provider": provider, "baseUrl": "https://example.test",
        "input": ["text"], "reasoning": false, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 1000,
    })).map(Arc::new)
}

#[tokio::test]
async fn all_three_formats_use_resolved_auth_for_stream_and_stream_simple() -> TestResult {
    let oauth = oauth_credential(&access_token(), 4_102_444_800_000.0);
    let store = Arc::new(InMemoryCredentialStore::new(
        [("openai-codex".into(), Credential::OAuth(oauth))].into(),
    ));
    let env = Arc::new(EnvContext::new(
        |name: &str| (name == "OPENAI_API_KEY").then(|| "sk-session-key".into()),
        None,
    ));
    let models = Arc::new(Models::new(store, env));
    let requests = Arc::new(Mutex::new(Vec::new()));
    for (api, provider, path) in [
        ("openai-completions", "openai", "/chat/completions"),
        ("openai-responses", "openai", "/responses"),
        ("openai-codex-responses", "openai-codex", "/codex/responses"),
    ] {
        for simple in [false, true] {
            let base = StreamOptions {
                auth: Some(models.clone()),
                fetch: Some(Arc::new(FetchFn({
                    let requests = requests.clone();
                    move |request: &HttpRequest| {
                        requests.lock().unwrap().push(request.clone());
                        response(400, "end of mocked request")
                    }
                }))),
                ..Default::default()
            };
            let model = model(api, provider)?;
            let ctx = TranscriptContext::default();
            let stream = if simple {
                let entry = match api {
                    "openai-completions" => openai_completions::stream_simple,
                    "openai-responses" => openai_responses::stream_simple,
                    _ => openai_codex_responses::stream_simple,
                };
                entry(
                    model,
                    ctx,
                    SimpleStreamOptions {
                        stream: base,
                        ..Default::default()
                    },
                )?
            } else {
                match api {
                    "openai-completions" => openai_completions::stream(
                        model,
                        ctx,
                        OpenAICompletionsOptions {
                            stream: base,
                            ..Default::default()
                        },
                    ),
                    "openai-responses" => openai_responses::stream(
                        model,
                        ctx,
                        OpenAIResponsesOptions {
                            stream: base,
                            ..Default::default()
                        },
                    ),
                    _ => openai_codex_responses::stream(
                        model,
                        ctx,
                        OpenAICodexResponsesOptions {
                            stream: base,
                            ..Default::default()
                        },
                    ),
                }
            };
            stream.result().await?;
            let request = requests
                .lock()
                .unwrap()
                .pop()
                .ok_or("stream did not make a request")?;
            assert_eq!(request.url, format!("https://example.test{path}"));
            if provider == "openai-codex" {
                assert_eq!(request.headers["chatgpt-account-id"], "acct-rust");
                assert_eq!(
                    request.headers["authorization"],
                    format!("Bearer {}", access_token())
                );
            } else {
                assert_eq!(request.headers["authorization"], "Bearer sk-session-key");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn resolves_credential_from_existing_auth_json() -> TestResult {
    let saved = json!({
        "openai-codex": {
            "type": "oauth", "access": "imported-access", "refresh": "disabled-for-tests",
            "expires": 4_102_444_800_000.0, "accountId": "imported-account",
        },
        "openai": { "type": "api_key", "key": "imported-key" },
    });
    let credentials = serde_json::from_value(saved.clone())?;
    assert_eq!(serde_json::to_value(&credentials)?, saved);

    let models = Models::new(
        Arc::new(InMemoryCredentialStore::new(credentials)),
        Arc::new(EmptyAuthContext),
    );
    let resolved = models
        .get_auth("openai-codex", AuthResolutionOverrides::default())
        .await?
        .ok_or("missing imported OAuth token")?;
    assert_eq!(resolved.auth.api_key.as_deref(), Some("imported-access"));
    assert_eq!(resolved.source.as_deref(), Some("OAuth"));
    Ok(())
}

fn plain_credential(access: &str) -> OAuthCredential {
    oauth_credential(access, 0.0)
}

fn no_fetch() -> Arc<dyn Fetch> {
    Arc::new(FetchFn(|_: &HttpRequest| panic!("unexpected request")))
}

fn copilot(fetch: Arc<dyn Fetch>) -> GitHubCopilotOAuth {
    GitHubCopilotOAuth::new(fetch, Arc::new(|_: &str| true))
}

#[test]
fn identifies_only_subscription_backed_oauth_flows_as_subscriptions() {
    let context = Arc::new(EmptyAuthContext);
    let flows: [Box<dyn OAuthAuth>; 6] = [
        Box::new(AnthropicOAuth::new(context.clone(), no_fetch())),
        Box::new(OpenAIChatGPTOAuth::new(context.clone(), no_fetch())),
        Box::new(OpenAICodexOAuth::new(
            context.clone(),
            no_fetch(),
            Arc::new(|_: &Url| {}),
        )),
        Box::new(copilot(no_fetch())),
        Box::new(KimiCodingOAuth::new(context.clone(), no_fetch())),
        Box::new(XaiOAuth::new(no_fetch())),
    ];
    assert!(flows.iter().all(|oauth| oauth.is_subscription()));
    assert!(!OpenRouterOAuth::new(context, no_fetch()).is_subscription());
}

#[tokio::test]
async fn anthropic_to_auth_derives_api_key_from_access_token() -> TestResult {
    let oauth = AnthropicOAuth::new(Arc::new(EmptyAuthContext), no_fetch());
    let auth = oauth.to_auth(&plain_credential("token")).await?;
    assert_eq!(auth.api_key.as_deref(), Some("token"));
    assert!(auth.headers.is_empty() && auth.base_url.is_none());
    Ok(())
}

#[tokio::test]
async fn xai_to_auth_derives_api_key_from_access_token() -> TestResult {
    let auth = XaiOAuth::new(no_fetch())
        .to_auth(&plain_credential("token"))
        .await?;
    assert_eq!(auth.api_key.as_deref(), Some("token"));
    assert!(auth.headers.is_empty() && auth.base_url.is_none());
    Ok(())
}

#[tokio::test]
async fn github_copilot_to_auth_derives_base_url_from_token_proxy_endpoint() -> TestResult {
    let access = "tid=abc;exp=123;proxy-ep=proxy.enterprise.example;rest";
    let auth = copilot(no_fetch())
        .to_auth(&plain_credential(access))
        .await?;
    assert_eq!(auth.api_key.as_deref(), Some(access));
    assert_eq!(
        auth.base_url.as_deref(),
        Some("https://api.enterprise.example")
    );
    assert!(auth.headers.is_empty());
    Ok(())
}

#[tokio::test]
async fn github_copilot_to_auth_falls_back_to_enterprise_domain_then_individual_endpoint()
-> TestResult {
    let oauth = copilot(no_fetch());
    let mut enterprise = plain_credential("no-proxy-ep");
    enterprise
        .extra
        .insert("enterpriseUrl".into(), json!("https://company.ghe.com"));
    assert_eq!(
        oauth.to_auth(&enterprise).await?.base_url.as_deref(),
        Some("https://copilot-api.company.ghe.com")
    );
    assert_eq!(
        oauth
            .to_auth(&plain_credential("no-proxy-ep"))
            .await?
            .base_url
            .as_deref(),
        Some("https://api.individual.githubcopilot.com")
    );
    Ok(())
}

#[tokio::test]
async fn anthropic_refresh_exchanges_refresh_token_and_returns_typed_credential() -> TestResult {
    let oauth = AnthropicOAuth::new(
        Arc::new(EmptyAuthContext),
        Arc::new(FetchFn(|_: &HttpRequest| {
            response(
                200,
                json!({"access_token": "new-access", "refresh_token": "new-refresh", "expires_in": 3600})
                    .to_string(),
            )
        })),
    );
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as f64;
    let refreshed = oauth
        .refresh(&oauth_credential("old", 0.0), &CancellationToken::new())
        .await?;
    assert_eq!(refreshed.access, "new-access");
    assert_eq!(refreshed.refresh, "new-refresh");
    assert!(refreshed.expires > before);
    Ok(())
}

#[tokio::test]
async fn github_copilot_refresh_preserves_enterprise_domain() -> TestResult {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let oauth = copilot(Arc::new(FetchFn({
        let urls = urls.clone();
        move |request: &HttpRequest| {
            urls.lock().unwrap().push(request.url.clone());
            if request.url.ends_with("/models") {
                response(200, json!({"data": []}).to_string())
            } else {
                response(
                    200,
                    json!({"token": "new-token", "expires_at": 9_999_999_999u64}).to_string(),
                )
            }
        }
    })));
    let mut credential = oauth_credential("old", 0.0);
    credential.refresh = "gh-token".into();
    credential
        .extra
        .insert("enterpriseUrl".into(), json!("company.ghe.com"));
    let refreshed = oauth
        .refresh(&credential, &CancellationToken::new())
        .await?;
    assert_eq!(refreshed.access, "new-token");
    assert_eq!(refreshed.extra["enterpriseUrl"], "company.ghe.com");
    assert!(urls.lock().unwrap()[0].contains("api.company.ghe.com"));
    Ok(())
}

async fn stored_credential_resolves(
    provider: &str,
    access: &str,
    oauth: Arc<dyn OAuthAuth>,
) -> Result<pixy_ai::auth::types::AuthResult, Box<dyn Error>> {
    let store = Arc::new(InMemoryCredentialStore::default());
    store
        .modify(
            provider,
            Box::new({
                let access = access.to_owned();
                move |_| {
                    Box::pin(async move {
                        Ok(Some(Credential::OAuth(OAuthCredential {
                            access,
                            refresh: "r".into(),
                            expires: unix_millis() + 10.0 * 60_000.0,
                            extra: Default::default(),
                        })))
                    })
                }
            }),
            AuthOperationOptions::default(),
        )
        .await?;
    let mut models = Models::new(store, Arc::new(EmptyAuthContext));
    let lazy = LazyOAuth::new("Lazy", true, None, move || {
        let oauth = oauth.clone();
        Box::pin(async move { Ok(oauth) })
    });
    models.set_provider_auth(
        provider,
        ProviderAuth {
            oauth: Some(Arc::new(lazy)),
            api_key: None,
        },
    );
    models
        .get_auth(provider, AuthResolutionOverrides::default())
        .await?
        .ok_or_else(|| "missing OAuth result".into())
}

fn unix_millis() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

#[tokio::test]
async fn resolves_stored_anthropic_oauth_credentials_via_the_lazy_flow() -> TestResult {
    let oauth = Arc::new(AnthropicOAuth::new(Arc::new(EmptyAuthContext), no_fetch()));
    let result = stored_credential_resolves("anthropic", "oauth-access-token", oauth).await?;
    assert_eq!(result.auth.api_key.as_deref(), Some("oauth-access-token"));
    assert_eq!(result.source.as_deref(), Some("OAuth"));
    Ok(())
}

#[tokio::test]
async fn resolves_stored_github_copilot_oauth_credentials_including_per_credential_base_url()
-> TestResult {
    let access = "tid=abc;exp=123;proxy-ep=proxy.business.githubcopilot.com;rest";
    let result =
        stored_credential_resolves("github-copilot", access, Arc::new(copilot(no_fetch()))).await?;
    assert_eq!(result.auth.api_key.as_deref(), Some(access));
    assert_eq!(
        result.auth.base_url.as_deref(),
        Some("https://api.business.githubcopilot.com")
    );
    Ok(())
}

#[test]
fn openai_exposes_chatgpt_oauth_alongside_api_key_auth() {
    let provider = pixy_ai::providers::openai::openai_provider(Arc::new(
        pixy_ai::auth::context::EmptyAuthContext,
    ));
    let auth = provider.auth();
    assert!(auth.api_key.is_some());
    let oauth = auth.oauth.as_ref().expect("oauth");
    assert_eq!(oauth.name(), "OpenAI (ChatGPT subscription)");
    assert!(oauth.is_subscription());
    assert_eq!(oauth.login_label(), Some("Sign in with ChatGPT"));
}
