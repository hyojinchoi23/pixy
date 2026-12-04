use std::{fs, path::Path, sync::Arc};

use bytes::Bytes;
use futures::future::BoxFuture;
use pixy_ai::{
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
};
use pixy_core::{
    config::AppConfig,
    core::{
        model_runtime::{
            CatalogErrorScope, CatalogRefreshOptions, CreateModelRuntimeOptions, ModelRuntime,
            ModelsPath,
        },
        session_environment::SessionEnvironment,
    },
};
use pixy_identity::{
    CATALOG_BASE_URL, EXTERNAL_CATALOG_VERSION_QUERY, PROVIDER_USER_AGENT_VERSION_PREFIX,
};
use tempfile::TempDir;

use crate::{
    fake_http::{Response, Server},
    utils::fakes::{ScriptedFetcher, Step},
};

pub(crate) const FUTURE: &str = "Fri, 01 Jan 2100 00:00:00 GMT";

pub(crate) async fn runtime(root: &Path, credentials: serde_json::Value) -> ModelRuntime {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(agent.join("auth.json"), credentials.to_string()).unwrap();
    let environment = {
        let agent = agent.clone();
        SessionEnvironment::new(root.join("project"), root, move |name| {
            (name == "PIXY_CODING_AGENT_DIR").then(|| agent.to_string_lossy().into_owned())
        })
    };
    ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            auth_path: Some(agent.join("auth.json")),
            models_path: ModelsPath::File(agent.join("models.json")),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

pub(crate) fn fake_model(provider: &str, id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": "Fake",
        "api": "anthropic-messages",
        "provider": provider,
        "baseUrl": "https://api.invalid",
        "input": ["text"],
        "reasoning": false,
        "cost": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 1000,
        "maxTokens": 100,
    })
}

pub(crate) fn has_model(runtime: &ModelRuntime, provider: &str, id: &str) -> bool {
    runtime
        .get_models(Some(provider))
        .iter()
        .any(|model| model.id == id)
}

fn options(server: &Server, force: bool) -> CatalogRefreshOptions {
    CatalogRefreshOptions {
        force,
        catalog_base_url: Some(server.url()),
        providers: Some(vec!["anthropic".into()]),
        ..Default::default()
    }
}

#[tokio::test]
async fn fetches_validates_and_reports_a_provider_catalog() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(
        dir.path(),
        serde_json::json!({"anthropic": {"type": "api_key", "key": "k"}}),
    )
    .await;
    let fetcher = Arc::new(ScriptedFetcher::new(vec![
        Step::Response {
            status: 200,
            headers: vec![
                ("content-type", "application/json".into()),
                ("last-modified", FUTURE.into()),
                ("etag", "\"etag-1\"".into()),
            ],
            body: serde_json::json!({"models": [fake_model("x", "claude-fake-1")]})
                .to_string()
                .into_bytes(),
            dropped: None,
        },
        Step::status(304, ""),
        Step::status(500, "{}"),
        Step::status(500, "{}"),
        Step::status(500, "{}"),
        Step::status(404, "{}"),
    ]));
    let options = |force| CatalogRefreshOptions {
        force,
        fetcher: Some(fetcher.clone()),
        providers: Some(vec!["anthropic".into()]),
        ..Default::default()
    };

    let result = runtime.refresh_catalogs(options(false)).await;
    assert!(
        result.errors.is_empty(),
        "{:?}",
        result
            .errors
            .iter()
            .map(|e| &e.1.message)
            .collect::<Vec<_>>()
    );
    assert!(has_model(&runtime, "anthropic", "claude-fake-1"));
    let store = fs::read_to_string(dir.path().join("agent/models-store.json")).unwrap();
    assert!(
        store.contains("claude-fake-1") && store.contains("etag-1"),
        "{store}"
    );
    assert_eq!(fetcher.calls(), 1);

    let again = runtime.refresh_catalogs(options(false)).await;
    assert!(again.errors.is_empty());
    assert_eq!(fetcher.calls(), 1, "inside the refresh interval");

    let forced = runtime.refresh_catalogs(options(true)).await;
    assert!(forced.errors.is_empty());
    assert_eq!(fetcher.calls(), 2);
    assert!(has_model(&runtime, "anthropic", "claude-fake-1"));

    let failed = runtime.refresh_catalogs(options(true)).await;
    assert_eq!(failed.errors.len(), 1);
    assert_eq!(
        failed.errors[0].0,
        CatalogErrorScope::Provider("anthropic".to_owned())
    );
    assert!(
        failed.errors[0]
            .1
            .message
            .contains("Model catalog request failed for anthropic: 500"),
        "{}",
        failed.errors[0].1.message
    );
    assert!(has_model(&runtime, "anthropic", "claude-fake-1"));

    let missing = runtime.refresh_catalogs(options(true)).await;
    assert!(missing.errors.is_empty());
    assert!(!has_model(&runtime, "anthropic", "claude-fake-1"));

    let requests = fetcher.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    let expected_url = format!(
        "{CATALOG_BASE_URL}/api/models/providers/anthropic?types=chat%2Cimage%2Cclassifier&{EXTERNAL_CATALOG_VERSION_QUERY}=1.7.1"
    );
    let mut headers = vec![
        ("accept".into(), "application/json".into()),
        (
            "User-Agent".into(),
            format!(
                "{PROVIDER_USER_AGENT_VERSION_PREFIX}{}",
                AppConfig::default().version()
            ),
        ),
    ];
    assert_eq!(requests[0].headers, headers);
    headers.push(("if-none-match".into(), "\"etag-1\"".into()));
    for request in &requests[1..] {
        assert_eq!(request.headers, headers);
    }
    assert!(requests.iter().all(|request| request.url == expected_url));
}

#[tokio::test]
async fn skips_providers_without_configured_auth() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(dir.path(), serde_json::json!({})).await;
    let server = Server::start(|_| Response::json(200, serde_json::json!([])));
    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            catalog_base_url: Some(server.url()),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty());
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

struct CannedFetch {
    expected_url: &'static str,
    body: serde_json::Value,
}

impl Fetch for CannedFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        assert_eq!(request.url, self.expected_url);
        let body = Bytes::from(self.body.to_string());
        Box::pin(async move {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers: Default::default(),
                },
                body: Some(Box::pin(futures::stream::once(async move { Ok(body) }))),
            })
        })
    }
}

#[tokio::test]
async fn personalizes_the_openrouter_catalog_to_the_account() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("agent")).unwrap();
    fs::write(
        dir.path().join("agent/models.json"),
        serde_json::json!({"providers": {"openrouter": {"baseUrl": "https://openrouter.example/api/v1"}}})
            .to_string(),
    )
    .unwrap();
    let mut runtime = runtime(
        dir.path(),
        serde_json::json!({"openrouter": {"type": "api_key", "key": "k"}}),
    )
    .await;
    let kept = runtime.get_models(Some("openrouter"))[0].id.clone();
    let server = Server::start(|_| Response::json(404, serde_json::json!({})));
    let fetch = CannedFetch {
        expected_url: "https://openrouter.example/api/v1/models/user",
        body: serde_json::json!({"data": [{"id": kept, "context_length": 777}]}),
    };
    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            catalog_base_url: Some(server.url()),
            providers: Some(vec!["openrouter".into()]),
            provider_fetch: Some(Arc::new(fetch)),
            ..Default::default()
        })
        .await;
    assert!(
        result.errors.is_empty(),
        "{:?}",
        result
            .errors
            .iter()
            .map(|e| &e.1.message)
            .collect::<Vec<_>>()
    );
    let models = runtime.get_models(Some("openrouter"));
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, kept);
    assert_eq!(models[0].context_window, 777);
}

#[tokio::test]
async fn refreshes_openrouter_personally_and_other_providers_remotely() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(
        dir.path(),
        serde_json::json!({
            "anthropic": {"type": "api_key", "key": "test-key"},
            "openrouter": {"type": "api_key", "key": "test-key"}
        }),
    )
    .await;
    let baseline = runtime.get_models(Some("anthropic"))[0].id.clone();
    let kept = runtime.get_models(Some("openrouter"))[0].id.clone();
    let fetcher = Arc::new(ScriptedFetcher::new(vec![
        Step::Response {
            status: 200,
            headers: vec![("last-modified", FUTURE.into())],
            body: serde_json::json!({"models": [fake_model("anthropic", "claude-fake-1")]})
                .to_string()
                .into_bytes(),
            dropped: None,
        },
        Step::status(404, "{}"),
    ]));
    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            fetcher: Some(fetcher.clone()),
            providers: Some(vec!["openrouter".into(), "anthropic".into()]),
            provider_fetch: Some(Arc::new(CannedFetch {
                expected_url: "https://openrouter.ai/api/v1/models/user",
                body: serde_json::json!({"data": [{"id": kept, "context_length": 777}]}),
            })),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(fetcher.calls(), 2);
    assert!(has_model(&runtime, "anthropic", &baseline));
    assert!(has_model(&runtime, "anthropic", "claude-fake-1"));
    let personalized = runtime.get_models(Some("openrouter"));
    assert_eq!(personalized.len(), 1);
    assert_eq!(personalized[0].id, kept);
    assert_eq!(personalized[0].context_window, 777);
}

#[tokio::test]
async fn keeps_a_catalog_with_an_invalid_model_off_the_disk() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(
        dir.path(),
        serde_json::json!({"anthropic": {"type": "api_key", "key": "k"}}),
    )
    .await;
    let server = Server::start(|_| Response {
        status: 200,
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("last-modified".into(), FUTURE.into()),
        ],
        body: serde_json::json!({"models": [{"id": "broken", "type": "chat"}]}).to_string(),
    });
    let result = runtime.refresh_catalogs(options(&server, true)).await;
    assert_eq!(result.errors.len(), 1);
    assert_eq!(
        result.errors[0].0,
        CatalogErrorScope::Provider("anthropic".to_owned())
    );
    let store = fs::read_to_string(dir.path().join("agent/models-store.json")).unwrap_or_default();
    assert!(!store.contains("broken"), "{store}");
}

#[tokio::test]
async fn gives_openai_copilot_and_openrouter_a_subscription_login() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(dir.path(), serde_json::json!({})).await;
    for id in [
        "anthropic",
        "openai",
        "github-copilot",
        "openrouter",
        "kimi-coding",
        "meta",
        "xai",
    ] {
        let provider = runtime.get_provider(id).unwrap();
        assert!(provider.auth.oauth.is_some(), "{id}");
        assert!(provider.auth.api_key.is_some(), "{id}");
    }
}

#[tokio::test]
async fn rejects_an_old_gateway_config_and_ignores_radius_credentials() {
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("models.json"),
        serde_json::json!({"providers": {"acme": {
            "baseUrl": "https://gateway.invalid/v1",
            "oauth": "radius",
        }}})
        .to_string(),
    )
    .unwrap();
    let credentials = serde_json::json!({
        "radius": {"type": "oauth", "access": "test-access", "refresh": "test-refresh", "expires": 4_102_444_800_000_i64},
        "acme": {"type": "api_key", "key": "test-key"},
    });
    let mut runtime = runtime(dir.path(), credentials).await;
    assert!(runtime.get_provider("radius").is_none());
    assert!(!runtime.is_using_oauth("radius"));
    assert!(runtime.get_provider("acme").is_none());
    assert_eq!(
        runtime.get_error().as_deref(),
        Some(
            format!(
                "Invalid models.json schema: providers.acme.oauth: OAuth configuration is not supported\n\nFile: {}",
                agent.join("models.json").display()
            )
            .as_str()
        )
    );

    let fetcher = Arc::new(ScriptedFetcher::new(vec![]));
    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            providers: Some(vec!["radius".into(), "acme".into()]),
            fetcher: Some(fetcher.clone()),
            provider_fetch: Some(Arc::new(CannedFetch {
                expected_url: "https://openrouter.ai/api/v1/models/user",
                body: serde_json::json!({}),
            })),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(fetcher.calls(), 0);
    assert!(runtime.get_models(Some("radius")).is_empty());
    assert!(runtime.get_models(Some("acme")).is_empty());
}

#[tokio::test]
async fn rejects_a_gateway_config_for_the_builtin_openrouter_provider() {
    for oauth in [serde_json::json!("radius"), serde_json::Value::Null] {
        let dir = TempDir::new().unwrap();
        let agent = dir.path().join("agent");
        fs::create_dir_all(&agent).unwrap();
        let models_path = agent.join("models.json");
        fs::write(
            &models_path,
            serde_json::json!({"providers": {"openrouter": {
                "baseUrl": "https://gateway.invalid/v1",
                "oauth": oauth,
            }}})
            .to_string(),
        )
        .unwrap();
        let mut runtime = runtime(
            dir.path(),
            serde_json::json!({"openrouter": {"type": "api_key", "key": "test-key"}}),
        )
        .await;
        assert_eq!(
            runtime.get_error().as_deref(),
            Some(
                format!(
                    "Invalid models.json schema: providers.openrouter.oauth: OAuth configuration is not supported\n\nFile: {}",
                    models_path.display()
                )
                .as_str()
            )
        );

        let result = runtime
            .refresh_catalogs(CatalogRefreshOptions {
                providers: Some(vec!["openrouter".into()]),
                fetcher: Some(Arc::new(ScriptedFetcher::new(vec![Step::status(
                    404, "{}",
                )]))),
                provider_fetch: Some(Arc::new(CannedFetch {
                    expected_url: "https://openrouter.ai/api/v1/models/user",
                    body: serde_json::json!({"data": []}),
                })),
                ..Default::default()
            })
            .await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }
}
