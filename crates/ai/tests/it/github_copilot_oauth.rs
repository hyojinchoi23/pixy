use crate::{oauth_support::*, support::Interaction};

use std::{
    collections::VecDeque,
    error::Error,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::future::BoxFuture;
use pixy_ai::{
    auth::{
        context::EmptyAuthContext,
        credential_store::InMemoryCredentialStore,
        oauth::github_copilot::GitHubCopilotOAuth,
        types::{
            AuthEvent, AuthFuture, AuthOperationOptions, AuthPrompt, AuthResultValue, AuthType,
            Credential, CredentialStore, LoginOptions, OAuthAuth, OAuthCredential, ProviderAuth,
        },
    },
    models::Models,
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse},
};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;
type Reply = Result<HttpResponse, StreamError>;
type PolicyFn = Box<dyn Fn(&str) -> Reply + Send + Sync>;

const ACCESS_TOKEN: &str = "tid=test;exp=9999999999;proxy-ep=proxy.individual.githubcopilot.com;";
const MODELS_URL: &str = "https://api.individual.githubcopilot.com/models";
const KNOWN: [&str; 3] = ["known-picker", "known-disabled", "known-hidden"];

struct Router<F>(F);

impl<F: Fn(&HttpRequest) -> Reply + Send + Sync> Fetch for Router<F> {
    fn fetch<'a>(&'a self, request: &'a HttpRequest) -> BoxFuture<'a, Reply> {
        Box::pin(async move { (self.0)(request) })
    }
}

fn is_known(id: &str) -> bool {
    KNOWN.contains(&id)
}

fn oauth(fetch: impl Fn(&HttpRequest) -> Reply + Send + Sync + 'static) -> GitHubCopilotOAuth {
    GitHubCopilotOAuth::new(Arc::new(Router(fetch)), Arc::new(is_known))
}

fn ok(value: Value) -> Reply {
    Ok(json_response(200, value))
}

fn device_code(uri: &str, interval: u64, expires_in: u64) -> Value {
    json!({
        "device_code": "device-code", "user_code": "ABCD-EFGH",
        "verification_uri": uri, "interval": interval, "expires_in": expires_in,
    })
}

fn picker(id: &str) -> Value {
    json!({"id": id, "model_picker_enabled": true, "capabilities": {"supports": {"tool_calls": true}}})
}

fn ids(credential: &OAuthCredential, key: &str) -> Vec<String> {
    credential.extra[key]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn stored(access: &str, refresh: &str, enterprise: Option<&str>) -> OAuthCredential {
    OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: 0.0,
        extra: enterprise
            .map(|domain| {
                [("enterpriseUrl".to_owned(), json!(domain))]
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default(),
    }
}

async fn refresh_models(data: Vec<Value>, proxy_host: &str) -> AuthResultValue<OAuthCredential> {
    let access = format!("tid=test;exp=9999999999;proxy-ep={proxy_host};");
    let models_url = format!(
        "https://{}/models",
        proxy_host.replacen("proxy.", "api.", 1)
    );
    let oauth = oauth({
        let access = access.clone();
        move |request: &HttpRequest| {
            if request.url.contains("/copilot_internal/v2/token") {
                return ok(json!({"token": access, "expires_at": 9_999_999_999u64}));
            }
            assert_eq!(request.url, models_url);
            assert_eq!(request.headers["authorization"], format!("Bearer {access}"));
            ok(json!({"data": data}))
        }
    });
    oauth
        .refresh(
            &stored("old-access-token", "ghu_refresh_token", None),
            &CancellationToken::new(),
        )
        .await
}

fn silent_interaction() -> Interaction<
    impl Fn(AuthPrompt, CancellationToken) -> AuthFuture<'static, String> + Send + Sync,
    impl Fn(AuthEvent) + Send + Sync,
> {
    Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok(String::new()) }) },
        notify: |_| {},
    }
}

struct LoginMock {
    models: Box<dyn Fn() -> Reply + Send + Sync>,
    policy: Option<PolicyFn>,
}

impl LoginMock {
    fn route(&self, request: &HttpRequest) -> Reply {
        let url = request.url.as_str();
        if url.ends_with("/login/device/code") {
            return ok(device_code("https://github.com/login/device", 1, 900));
        }
        if url.ends_with("/login/oauth/access_token") {
            return ok(json!({"access_token": "ghu_refresh_token"}));
        }
        if url.contains("/copilot_internal/v2/token") {
            return ok(json!({"token": ACCESS_TOKEN, "expires_at": 9_999_999_999u64}));
        }
        if url == MODELS_URL {
            return (self.models)();
        }
        let prefix = format!("{MODELS_URL}/");
        if let Some(id) = url
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix("/policy"))
        {
            return (self.policy.as_ref().expect("unexpected policy request"))(id);
        }
        panic!("unexpected fetch URL: {url}")
    }
}

fn login_oauth(mock: LoginMock) -> GitHubCopilotOAuth {
    oauth(move |request| mock.route(request))
}

async fn plain_login(oauth: &GitHubCopilotOAuth) -> AuthResultValue<OAuthCredential> {
    oauth
        .login(
            &silent_interaction(),
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn filters_models_to_the_authenticated_account_picker_catalog() -> TestResult {
    let credential = refresh_models(
        vec![
            picker("known-picker"),
            json!({"id": "known-disabled", "model_picker_enabled": true, "policy": {"state": "disabled"},
                   "capabilities": {"supports": {"tool_calls": true}}}),
            json!({"id": "known-hidden", "model_picker_enabled": false, "policy": {"state": "enabled"},
                   "capabilities": {"supports": {"tool_calls": true}}}),
        ],
        "proxy.individual.githubcopilot.com",
    )
    .await?;
    assert_eq!(ids(&credential, "availableModelIds"), ["known-picker"]);
    Ok(())
}

#[tokio::test]
async fn filters_classifier_models_to_the_decision_models_in_the_account_catalog() -> TestResult {
    let credential = refresh_models(
        vec![
            json!({"id": "known-picker", "model_picker_enabled": true,
                   "capabilities": {"type": "chat", "supports": {"tool_calls": true}}}),
            json!({"id": "gpt-6-luna-decisions", "model_picker_enabled": false,
                   "capabilities": {"type": "decisions", "supports": {}}}),
            json!({"id": "disabled-decisions", "model_picker_enabled": false, "policy": {"state": "disabled"},
                   "capabilities": {"type": "decisions", "supports": {}}}),
        ],
        "proxy.business.githubcopilot.com",
    )
    .await?;
    assert_eq!(ids(&credential, "availableModelIds"), ["known-picker"]);
    assert_eq!(
        ids(&credential, "availableClassifierModelIds"),
        ["gpt-6-luna-decisions"]
    );
    Ok(())
}

#[tokio::test]
async fn falls_back_to_explicitly_enabled_policy_models_when_the_picker_catalog_is_empty()
-> TestResult {
    let supports = json!({"supports": {"tool_calls": true}});
    let credential = refresh_models(
        vec![
            json!({"id": "known-picker", "model_picker_enabled": false, "policy": {"state": "enabled"}, "capabilities": supports}),
            json!({"id": "policy-disabled-model", "model_picker_enabled": false, "policy": {"state": "disabled"}, "capabilities": supports}),
            json!({"id": "unconfigured-model", "model_picker_enabled": false, "capabilities": supports}),
            json!({"id": "tool-incapable-model", "model_picker_enabled": false, "policy": {"state": "enabled"},
                   "capabilities": {"supports": {"tool_calls": false}}}),
        ],
        "proxy.individual.githubcopilot.com",
    )
    .await?;
    assert_eq!(ids(&credential, "availableModelIds"), ["known-picker"]);
    Ok(())
}

#[tokio::test]
async fn does_not_fall_back_to_policy_models_for_non_individual_accounts() -> TestResult {
    let credential = refresh_models(
        vec![
            json!({"id": "gpt-4.1", "model_picker_enabled": false, "policy": {"state": "enabled"},
                    "capabilities": {"supports": {"tool_calls": true}}}),
        ],
        "proxy.business.githubcopilot.com",
    )
    .await?;
    assert!(ids(&credential, "availableModelIds").is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_model_catalog_throttling_during_credential_refresh() {
    let catalog_requests = Arc::new(Mutex::new(0));
    let oauth = oauth({
        let catalog_requests = catalog_requests.clone();
        move |request: &HttpRequest| {
            if request.url.contains("/copilot_internal/v2/token") {
                return ok(json!({"token": ACCESS_TOKEN, "expires_at": 9_999_999_999u64}));
            }
            assert_eq!(request.url, MODELS_URL);
            *catalog_requests.lock().unwrap() += 1;
            Ok(response_with_headers(
                429,
                &[("retry-after", "0")],
                "{\"error\":\"too many requests\"}",
            ))
        }
    });
    let error = oauth
        .refresh(
            &stored("old-access-token", "ghu_refresh_token", None),
            &CancellationToken::new(),
        )
        .await
        .err()
        .expect("refresh should fail");
    assert!(error.message.contains("429"));
    assert_eq!(*catalog_requests.lock().unwrap(), 1);
}

#[tokio::test(start_paused = true)]
async fn reports_device_code_details_through_the_device_code_event() -> TestResult {
    let oauth = login_oauth(LoginMock {
        models: Box::new(|| ok(json!({"data": []}))),
        policy: None,
    });
    let events = events();
    let interaction = Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok(String::new()) }) },
        notify: {
            let events = events.clone();
            move |event| events.lock().unwrap().push(event)
        },
    };
    oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(
        events.lock().unwrap()[0],
        AuthEvent::DeviceCode {
            user_code: "ABCD-EFGH".into(),
            verification_uri: "https://github.com/login/device".into(),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
            interval_seconds: Some(1.0),
            expires_in_seconds: Some(900),
        }
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn updates_only_known_tool_capable_unconfigured_account_model_policies() -> TestResult {
    let catalog_requests = Arc::new(Mutex::new(0));
    let policy_ids = Arc::new(Mutex::new(Vec::new()));
    let entry = |id: &str, state: &str, tools: bool| {
        json!({"id": id, "model_picker_enabled": true, "policy": {"state": state},
               "capabilities": {"supports": {"tool_calls": tools}}})
    };
    let oauth = login_oauth(LoginMock {
        models: Box::new({
            let catalog_requests = catalog_requests.clone();
            move || {
                *catalog_requests.lock().unwrap() += 1;
                ok(json!({"data": [
                    entry("known-picker", "enabled", true),
                    entry("known-disabled", "unconfigured", true),
                    entry("remote-only-model", "unconfigured", true),
                    entry("known-hidden", "unconfigured", false),
                ]}))
            }
        }),
        policy: Some(Box::new({
            let policy_ids = policy_ids.clone();
            move |id| {
                policy_ids.lock().unwrap().push(id.to_owned());
                Ok(crate::fetch::response(200, ""))
            }
        })),
    });
    let credential = plain_login(&oauth).await?;
    assert_eq!(*catalog_requests.lock().unwrap(), 1);
    assert_eq!(*policy_ids.lock().unwrap(), ["known-disabled"]);
    assert_eq!(
        ids(&credential, "availableModelIds"),
        ["known-picker", "known-disabled", "remote-only-model"]
    );
    Ok(())
}

fn unconfigured(ids: &[&str]) -> Value {
    json!({"data": ids.iter().map(|id| json!({
        "id": id, "model_picker_enabled": true, "policy": {"state": "unconfigured"},
    })).collect::<Vec<_>>()})
}

#[tokio::test(start_paused = true)]
async fn retries_a_throttled_policy_update_after_retry_after() -> TestResult {
    let start = Instant::now();
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let oauth = login_oauth(LoginMock {
        models: Box::new(|| ok(unconfigured(&["known-picker"]))),
        policy: Some(Box::new({
            let attempts = attempts.clone();
            move |_| {
                let mut attempts = attempts.lock().unwrap();
                attempts.push(Instant::now() - start);
                if attempts.len() == 1 {
                    Ok(response_with_headers(
                        429,
                        &[("retry-after", "1")],
                        "{\"error\":\"too many requests\"}",
                    ))
                } else {
                    Ok(crate::fetch::response(200, ""))
                }
            }
        })),
    });
    plain_login(&oauth).await?;
    let attempts = attempts.lock().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[1] - attempts[0], Duration::from_secs(1));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn continues_policy_updates_after_a_transport_failure() -> TestResult {
    let policy_ids = Arc::new(Mutex::new(Vec::new()));
    let oauth = login_oauth(LoginMock {
        models: Box::new(|| ok(unconfigured(&["known-picker", "known-disabled"]))),
        policy: Some(Box::new({
            let policy_ids = policy_ids.clone();
            move |id| {
                let mut seen = policy_ids.lock().unwrap();
                seen.push(id.to_owned());
                if seen.len() == 1 {
                    Err(StreamError::new("fetch failed"))
                } else {
                    Ok(crate::fetch::response(200, ""))
                }
            }
        })),
    });
    let credential = plain_login(&oauth).await?;
    assert_eq!(
        *policy_ids.lock().unwrap(),
        ["known-picker", "known-disabled"]
    );
    assert_eq!(ids(&credential, "availableModelIds").len(), 2);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn stops_policy_updates_and_persists_authentication_when_the_retry_delay_exceeds_the_login_budget()
-> TestResult {
    let policy_ids = Arc::new(Mutex::new(Vec::new()));
    let oauth = login_oauth(LoginMock {
        models: Box::new(|| ok(unconfigured(&["known-picker", "known-disabled"]))),
        policy: Some(Box::new({
            let policy_ids = policy_ids.clone();
            move |id| {
                policy_ids.lock().unwrap().push(id.to_owned());
                Ok(response_with_headers(
                    429,
                    &[("retry-after", "5")],
                    "{\"error\":\"too many requests\"}",
                ))
            }
        })),
    });
    let store = Arc::new(InMemoryCredentialStore::default());
    let mut models = Models::new(store.clone(), Arc::new(EmptyAuthContext));
    models.set_provider_auth(
        "github-copilot",
        ProviderAuth {
            oauth: Some(Arc::new(oauth)),
            api_key: None,
        },
    );
    let credential = models
        .login(
            "github-copilot",
            AuthType::OAuth,
            &silent_interaction(),
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    let Credential::OAuth(oauth_credential) = &credential else {
        return Err("expected an OAuth credential".into());
    };
    assert_eq!(oauth_credential.access, ACCESS_TOKEN);
    assert_eq!(*policy_ids.lock().unwrap(), ["known-picker"]);
    let stored = store
        .read("github-copilot", AuthOperationOptions::default())
        .await?
        .ok_or("credential was not persisted")?;
    assert!(stored == credential);
    Ok(())
}

#[tokio::test]
async fn rejects_a_non_http_verification_uri_before_it_reaches_the_device_code_event() {
    let oauth = oauth(|request: &HttpRequest| {
        assert!(
            request.url.ends_with("/login/device/code"),
            "{}",
            request.url
        );
        ok(device_code("$(id>/tmp/pwned)", 1, 900))
    });
    let interaction = Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok(String::new()) }) },
        notify: |_| panic!("the device code event must not be emitted"),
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
    assert!(error.message.contains("Untrusted verification_uri"));
}

#[tokio::test(start_paused = true)]
async fn normalizes_verification_uri_before_it_reaches_the_device_code_event() -> TestResult {
    let raw = "https://github.com/login/\u{1b}]8;;evil";
    let normalized = url::Url::parse(raw)?.to_string();
    assert_ne!(normalized, raw);
    let oauth = oauth(move |request: &HttpRequest| {
        let url = request.url.as_str();
        if url.ends_with("/login/device/code") {
            return ok(device_code(raw, 1, 900));
        }
        if url.ends_with("/login/oauth/access_token") {
            return ok(json!({"access_token": "ghu_refresh_token"}));
        }
        if url.contains("/copilot_internal/v2/token") {
            return ok(json!({"token": ACCESS_TOKEN, "expires_at": 9_999_999_999u64}));
        }
        assert_eq!(url, MODELS_URL);
        ok(json!({"data": []}))
    });
    let events = events();
    let interaction = Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok(String::new()) }) },
        notify: {
            let events = events.clone();
            move |event| events.lock().unwrap().push(event)
        },
    };
    oauth
        .login(
            &interaction,
            LoginOptions::default(),
            &CancellationToken::new(),
        )
        .await?;
    let events = events.lock().unwrap();
    let AuthEvent::DeviceCode {
        verification_uri, ..
    } = &events[0]
    else {
        return Err("expected a device code event".into());
    };
    assert_eq!(verification_uri, &normalized);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn waits_before_polling_and_increases_the_interval_after_slow_down() -> TestResult {
    let start = Instant::now();
    let polls = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(VecDeque::from([
        json!({"error": "authorization_pending", "error_description": "pending"}),
        json!({"error": "slow_down", "error_description": "slow down", "interval": 7}),
        json!({"access_token": "ghu_refresh_token"}),
    ])));
    let oauth = oauth({
        let polls = polls.clone();
        move |request: &HttpRequest| {
            let url = request.url.as_str();
            if url.ends_with("/login/device/code") {
                assert_eq!(request.method, "POST");
                assert_eq!(request.headers["accept"], "application/json");
                assert_eq!(
                    request.headers["content-type"],
                    "application/x-www-form-urlencoded"
                );
                let body =
                    String::from_utf8_lossy(request.body_bytes.as_deref().unwrap()).into_owned();
                assert!(body.contains("client_id=") && body.contains("scope=read%3Auser"));
                return ok(device_code("https://github.com/login/device", 5, 900));
            }
            if url.ends_with("/login/oauth/access_token") {
                polls.lock().unwrap().push(Instant::now() - start);
                let body =
                    String::from_utf8_lossy(request.body_bytes.as_deref().unwrap()).into_owned();
                assert!(body.contains("client_id=") && body.contains("device_code=device-code"));
                assert!(
                    body.contains(
                        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"
                    )
                );
                return ok(replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected extra poll"));
            }
            if url.contains("/copilot_internal/v2/token") {
                return ok(json!({"token": ACCESS_TOKEN, "expires_at": 9_999_999_999u64}));
            }
            assert_eq!(url, MODELS_URL);
            ok(json!({"data": []}))
        }
    });
    plain_login(&oauth).await?;
    assert_eq!(*polls.lock().unwrap(), [5, 10, 17].map(Duration::from_secs));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn times_out_after_repeated_slow_down_responses() {
    let start = Instant::now();
    let polls = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(VecDeque::from([
        json!({"error": "slow_down", "error_description": "slow down"}),
        json!({"error": "slow_down", "error_description": "still too fast"}),
        json!({"error": "authorization_pending", "error_description": "pending"}),
    ])));
    let oauth = oauth({
        let polls = polls.clone();
        move |request: &HttpRequest| {
            if request.url.ends_with("/login/device/code") {
                return ok(device_code("https://github.com/login/device", 5, 25));
            }
            assert!(
                request.url.ends_with("/login/oauth/access_token"),
                "{}",
                request.url
            );
            polls.lock().unwrap().push(Instant::now() - start);
            ok(replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected extra poll"))
        }
    });
    let error = plain_login(&oauth)
        .await
        .err()
        .expect("login should time out");
    assert!(
        error
            .message
            .contains("Device flow timed out after one or more slow_down responses")
    );
    assert_eq!(*polls.lock().unwrap(), [5, 15].map(Duration::from_secs));
}

fn provider_model_ids() -> Vec<String> {
    pixy_ai::providers::all::get_builtin_models("github-copilot")
        .iter()
        .map(|model| model.id.clone())
        .collect()
}

async fn refresh_for_catalog(
    data: Vec<Value>,
    proxy_host: &str,
    known: Vec<String>,
) -> AuthResultValue<OAuthCredential> {
    let access = format!("tid=test;exp=9999999999;proxy-ep={proxy_host};");
    let models_url = format!(
        "https://{}/models",
        proxy_host.replacen("proxy.", "api.", 1)
    );
    let fetch = Router(move |request: &HttpRequest| {
        if request.url.contains("/copilot_internal/v2/token") {
            return ok(json!({"token": access, "expires_at": 9_999_999_999u64}));
        }
        assert_eq!(request.url, models_url);
        ok(json!({"data": data}))
    });
    GitHubCopilotOAuth::new(
        Arc::new(fetch),
        Arc::new(move |id: &str| known.iter().any(|candidate| candidate == id)),
    )
    .refresh(
        &stored("old-access-token", "ghu_refresh_token", None),
        &CancellationToken::new(),
    )
    .await
}

fn models_with(credential: OAuthCredential) -> Models {
    let store = InMemoryCredentialStore::new(
        [("github-copilot".to_owned(), Credential::OAuth(credential))]
            .into_iter()
            .collect(),
    );
    let mut models = pixy_ai::models::create_models(pixy_ai::models::CreateModelsOptions {
        credentials: Some(Arc::new(store)),
        ..Default::default()
    });
    models.set_provider(pixy_ai::providers::github_copilot::github_copilot_provider(
        Arc::new(EmptyAuthContext),
    ));
    models
}

#[tokio::test]
async fn models_filters_models_to_the_authenticated_account_picker_catalog() -> TestResult {
    let ids_in_catalog = provider_model_ids();
    let (picker_id, disabled_id, hidden_id) = (
        ids_in_catalog[0].clone(),
        ids_in_catalog[1].clone(),
        ids_in_catalog[2].clone(),
    );
    let credential = refresh_for_catalog(
        vec![
            picker(&picker_id),
            json!({"id": disabled_id, "model_picker_enabled": true, "policy": {"state": "disabled"},
                   "capabilities": {"supports": {"tool_calls": true}}}),
            json!({"id": hidden_id, "model_picker_enabled": false, "policy": {"state": "enabled"},
                   "capabilities": {"supports": {"tool_calls": true}}}),
        ],
        "proxy.individual.githubcopilot.com",
        ids_in_catalog,
    )
    .await?;
    assert_eq!(
        ids(&credential, "availableModelIds"),
        std::slice::from_ref(&picker_id)
    );
    let models = models_with(credential);
    let available = models
        .get_available(Some("github-copilot"), AuthOperationOptions::default())
        .await?;
    assert_eq!(
        available
            .iter()
            .map(|model| model.id.clone())
            .collect::<Vec<_>>(),
        [picker_id]
    );
    Ok(())
}

#[tokio::test]
async fn models_filters_classifier_models_to_the_decision_models_in_the_account_catalog()
-> TestResult {
    let picker_id = provider_model_ids()[0].clone();
    let mut known = provider_model_ids();
    known.push("gpt-6-luna-decisions".into());
    let credential = refresh_for_catalog(
        vec![
            json!({"id": picker_id, "model_picker_enabled": true,
                   "capabilities": {"type": "chat", "supports": {"tool_calls": true}}}),
            json!({"id": "gpt-6-luna-decisions", "model_picker_enabled": false,
                   "capabilities": {"type": "decisions", "supports": {}}}),
            json!({"id": "disabled-decisions", "model_picker_enabled": false, "policy": {"state": "disabled"},
                   "capabilities": {"type": "decisions", "supports": {}}}),
        ],
        "proxy.business.githubcopilot.com",
        known,
    )
    .await?;
    assert_eq!(
        ids(&credential, "availableModelIds"),
        std::slice::from_ref(&picker_id)
    );
    assert_eq!(
        ids(&credential, "availableClassifierModelIds"),
        ["gpt-6-luna-decisions"]
    );
    let models = models_with(credential);
    let classifiers = models
        .get_available_of_type(
            pixy_ai::types::ModelType::Classifier,
            Some("github-copilot"),
            AuthOperationOptions::default(),
        )
        .await?;
    assert_eq!(
        classifiers
            .iter()
            .map(|model| model.id().to_owned())
            .collect::<Vec<_>>(),
        ["gpt-6-luna-decisions"]
    );
    let all = models
        .get_all_available(Some("github-copilot"), AuthOperationOptions::default())
        .await?;
    assert_eq!(
        all.iter()
            .map(|model| model.id().to_owned())
            .collect::<Vec<_>>(),
        [picker_id, "gpt-6-luna-decisions".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn models_falls_back_to_explicitly_enabled_policy_models_when_the_picker_catalog_is_empty()
-> TestResult {
    let enabled_id = provider_model_ids()[0].clone();
    let supports = json!({"supports": {"tool_calls": true}});
    let credential = refresh_for_catalog(
        vec![
            json!({"id": enabled_id, "model_picker_enabled": false, "policy": {"state": "enabled"}, "capabilities": supports}),
            json!({"id": "policy-disabled-model", "model_picker_enabled": false, "policy": {"state": "disabled"}, "capabilities": supports}),
            json!({"id": "unconfigured-model", "model_picker_enabled": false, "capabilities": supports}),
            json!({"id": "tool-incapable-model", "model_picker_enabled": false, "policy": {"state": "enabled"},
                   "capabilities": {"supports": {"tool_calls": false}}}),
        ],
        "proxy.individual.githubcopilot.com",
        provider_model_ids(),
    )
    .await?;
    assert_eq!(
        ids(&credential, "availableModelIds"),
        std::slice::from_ref(&enabled_id)
    );
    let models = models_with(credential);
    let available = models
        .get_available(Some("github-copilot"), AuthOperationOptions::default())
        .await?;
    assert_eq!(
        available
            .iter()
            .map(|model| model.id.clone())
            .collect::<Vec<_>>(),
        [enabled_id]
    );
    Ok(())
}
