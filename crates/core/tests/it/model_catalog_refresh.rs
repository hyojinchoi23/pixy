use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, Ordering},
    },
};

use bytes::Bytes;
use futures::future::BoxFuture;
use pixy_ai::{
    types::{ModelType, StreamError},
    utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
};
use pixy_core::core::{
    model_runtime::{CatalogRefreshOptions, CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    session_environment::SessionEnvironment,
};
use tempfile::TempDir;

use crate::fake_http::{Response, Server};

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
    let status = Arc::new(AtomicU16::new(200));
    let validators = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let (mode, seen) = (status.clone(), validators.clone());
    let server = Server::start(move |request| {
        seen.lock()
            .unwrap()
            .push(request.header("if-none-match").map(str::to_owned));
        assert!(
            request
                .path
                .starts_with("/api/models/providers/anthropic?types=chat")
        );
        assert!(
            request
                .header("user-agent")
                .is_some_and(|agent| !agent.is_empty())
        );
        match mode.load(Ordering::SeqCst) {
            200 => Response {
                status: 200,
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("last-modified".into(), FUTURE.into()),
                    ("etag".into(), "\"etag-1\"".into()),
                ],
                body: serde_json::json!({"models": [fake_model("x", "claude-fake-1")]}).to_string(),
            },
            code => Response::json(code, serde_json::json!({})),
        }
    });

    let result = runtime.refresh_catalogs(options(&server, false)).await;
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
    assert_eq!(server.seen().len(), 1);

    let again = runtime.refresh_catalogs(options(&server, false)).await;
    assert!(again.errors.is_empty());
    assert_eq!(server.seen().len(), 1, "inside the refresh interval");

    status.store(304, Ordering::SeqCst);
    let forced = runtime.refresh_catalogs(options(&server, true)).await;
    assert!(forced.errors.is_empty());
    assert_eq!(server.seen().len(), 2);
    assert_eq!(validators.lock().unwrap()[1].as_deref(), Some("\"etag-1\""));
    assert!(has_model(&runtime, "anthropic", "claude-fake-1"));

    status.store(500, Ordering::SeqCst);
    let failed = runtime.refresh_catalogs(options(&server, true)).await;
    assert_eq!(failed.errors.len(), 1);
    assert_eq!(failed.errors[0].0, "anthropic");
    assert!(
        failed.errors[0]
            .1
            .message
            .contains("Model catalog request failed for anthropic: 500"),
        "{}",
        failed.errors[0].1.message
    );
    assert!(has_model(&runtime, "anthropic", "claude-fake-1"));

    status.store(404, Ordering::SeqCst);
    let missing = runtime.refresh_catalogs(options(&server, true)).await;
    assert!(missing.errors.is_empty());
    assert!(!has_model(&runtime, "anthropic", "claude-fake-1"));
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

struct CannedFetch(serde_json::Value);

impl Fetch for CannedFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        assert_eq!(
            request.url, "https://openrouter.example/api/v1/models/user",
            "{}",
            request.url
        );
        let body = Bytes::from(self.0.to_string());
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
    let fetch = CannedFetch(serde_json::json!({"data": [{"id": kept, "context_length": 777}]}));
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
async fn lists_models_of_a_user_radius_gateway_and_restores_them_offline() {
    let dir = TempDir::new().unwrap();
    let server = Server::start(|request| {
        assert_eq!(request.path, "/v1/config");
        Response::json(
            200,
            serde_json::json!({
                "baseUrl": "https://gateway.invalid/v1",
                "models": [{
                    "id": "gw-model",
                    "name": "Gateway Model",
                    "reasoning": true,
                    "input": ["text"],
                    "contextWindow": 1000,
                    "maxTokens": 100,
                    "cost": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0},
                }],
            }),
        )
    });
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    let models = serde_json::json!({"providers": {"acme": {
        "name": "Acme",
        "baseUrl": format!("{}/v1", server.url()),
        "oauth": "radius",
    }}});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
    let mut first = runtime(
        dir.path(),
        serde_json::json!({"acme": {"type": "api_key", "key": "k"}}),
    )
    .await;
    assert!(!has_model(&first, "acme", "gw-model"));

    let result = first
        .refresh_catalogs(CatalogRefreshOptions {
            providers: Some(vec!["acme".into()]),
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
    assert!(has_model(&first, "acme", "gw-model"));

    let second = runtime(
        dir.path(),
        serde_json::json!({"acme": {"type": "api_key", "key": "k"}}),
    )
    .await;
    assert!(has_model(&second, "acme", "gw-model"));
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
    assert_eq!(result.errors[0].0, "anthropic");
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
async fn does_not_ask_a_radius_gateway_for_its_config_without_a_credential() {
    let dir = TempDir::new().unwrap();
    let server = Server::start(|_| Response::json(200, serde_json::json!({})));
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("models.json"),
        serde_json::json!({"providers": {"radius": {
            "baseUrl": format!("{}/v1", server.url()),
            "oauth": "radius",
        }}})
        .to_string(),
    )
    .unwrap();
    let mut runtime = runtime(dir.path(), serde_json::json!({})).await;
    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            providers: Some(vec!["radius".into()]),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty());
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

struct GatewayFetch(serde_json::Value);

impl Fetch for GatewayFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        assert!(request.url.ends_with("/v1/config"), "{}", request.url);
        assert_eq!(
            request.headers.get("authorization").map(String::as_str),
            Some("Bearer radius-key")
        );
        let body = Bytes::from(self.0.to_string());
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
async fn lets_an_empty_radius_gateway_list_replace_the_baseline_and_keeps_other_model_types() {
    let dir = TempDir::new().unwrap();
    let mut first = runtime(
        dir.path(),
        serde_json::json!({"radius": {"type": "api_key", "key": "radius-key"}}),
    )
    .await;
    assert!(!first.get_models(Some("radius")).is_empty());
    let config = serde_json::json!({
        "baseUrl": "https://gateway.invalid/v1",
        "models": [],
        "decision": [{
            "id": "gw-decider",
            "name": "Decider",
            "input": ["text"],
            "contextWindow": 1000,
            "cost": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0},
        }],
    });
    let result = first
        .refresh_catalogs(CatalogRefreshOptions {
            providers: Some(vec!["radius".into()]),
            provider_fetch: Some(Arc::new(GatewayFetch(config))),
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
    let check = |runtime: &ModelRuntime| {
        assert!(runtime.get_models(Some("radius")).is_empty());
        assert!(
            runtime
                .get_models_of_type(ModelType::Classifier, Some("radius"))
                .iter()
                .any(|model| model.id() == "gw-decider")
        );
    };
    check(&first);
    let second = runtime(
        dir.path(),
        serde_json::json!({"radius": {"type": "api_key", "key": "radius-key"}}),
    )
    .await;
    check(&second);
}
