use std::{
    fs,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use futures::future::BoxFuture;
use pixy_ai::{
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
};
use pixy_core::core::{
    model_runtime::CatalogRefreshOptions,
    radius::{RADIUS_PROVIDER_ID, get_radius_gateway_url},
    session_environment::SessionEnvironment,
};
use pixy_identity::ENV_RADIUS_GATEWAY;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    fake_http::{Response, Server},
    model_catalog_refresh::runtime,
};

fn radius_config(base_url: &str) -> Value {
    json!({
        "baseUrl": base_url,
        "models": [{
            "id": "auto",
            "name": "Radius Auto",
            "reasoning": false,
            "input": ["text"],
            "cost": {"input": 1, "output": 2, "cacheRead": 0.1, "cacheWrite": 0.2},
            "contextWindow": 128000,
            "maxTokens": 16384,
        }],
    })
}

fn oauth_credential(extra: Value) -> Value {
    let mut credential = json!({
        "type": "oauth",
        "access": "access-token",
        "refresh": "refresh-token",
        "expires": 4_102_444_800_000_u64,
    });
    credential
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    credential
}

#[derive(Default)]
struct RecordingFetch {
    seen: Mutex<Vec<(String, Option<String>)>>,
    body: Option<Value>,
}

impl Fetch for RecordingFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.seen.lock().unwrap().push((
            request.url.clone(),
            request.headers.get("authorization").cloned(),
        ));
        let body = Bytes::from(self.body.clone().unwrap_or(Value::Null).to_string());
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
async fn restores_the_legacy_credential_catalog_without_network_access() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(
        dir.path(),
        json!({RADIUS_PROVIDER_ID: oauth_credential(json!({
            "gatewayConfig": radius_config("https://radius.example.com/v1"),
        }))}),
    )
    .await;

    let model = runtime.get_model(RADIUS_PROVIDER_ID, "auto").unwrap();
    assert_eq!(model.model.api, "pi-messages");
    assert_eq!(model.model.base_url, "https://radius.example.com/v1");
    assert_eq!(
        runtime.get_provider(RADIUS_PROVIDER_ID).unwrap().name,
        "Radius"
    );
    assert!(runtime.has_configured_auth(RADIUS_PROVIDER_ID));
}

#[tokio::test]
async fn fetches_and_stores_the_catalog_for_configured_radius_auth() {
    let dir = TempDir::new().unwrap();
    let credentials = json!({RADIUS_PROVIDER_ID: oauth_credential(json!({}))});
    let mut first = runtime(dir.path(), credentials.clone()).await;
    let fetch = Arc::new(RecordingFetch {
        body: Some(radius_config("https://radius.example.com/v1")),
        ..Default::default()
    });

    let result = first
        .refresh_catalogs(CatalogRefreshOptions {
            providers: Some(vec![RADIUS_PROVIDER_ID.into()]),
            provider_fetch: Some(fetch.clone()),
            ..Default::default()
        })
        .await;

    assert!(result.errors.is_empty());
    assert!(first.get_model(RADIUS_PROVIDER_ID, "auto").is_some());
    assert_eq!(
        fetch
            .seen
            .lock()
            .unwrap()
            .iter()
            .find(|(url, _)| url == "https://radius.pi.dev/v1/config")
            .map(|(_, authorization)| authorization.as_deref()),
        Some(Some("Bearer access-token"))
    );
    let second = runtime(dir.path(), credentials).await;
    assert!(second.get_model(RADIUS_PROVIDER_ID, "auto").is_some());
}

#[tokio::test]
async fn does_not_refresh_catalogs_over_the_network_by_default() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(
        dir.path(),
        json!({RADIUS_PROVIDER_ID: oauth_credential(json!({
            "gatewayConfig": radius_config("https://radius.example.com/v1"),
        }))}),
    )
    .await;

    assert!(runtime.get_model(RADIUS_PROVIDER_ID, "auto").is_some());
}

#[tokio::test]
async fn does_not_fetch_or_make_radius_models_available_without_configured_auth() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(dir.path(), json!({})).await;
    let fetch = Arc::new(RecordingFetch::default());

    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            provider_fetch: Some(fetch.clone()),
            ..Default::default()
        })
        .await;

    assert!(result.errors.is_empty());
    assert!(
        runtime
            .get_available_snapshot()
            .iter()
            .all(|model| model.model.provider != RADIUS_PROVIDER_ID)
    );
    assert!(
        fetch
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|(url, _)| !url.contains("radius.pi.dev/v1/config"))
    );
}

#[tokio::test]
async fn supports_custom_radius_gateways_from_models_json() {
    let dir = TempDir::new().unwrap();
    let server = Server::start(|_| Response::json(200, radius_config("http://localhost:8788/v1")));
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("models.json"),
        json!({"providers": {"radius-dev": {
            "name": "Radius (dev)",
            "baseUrl": server.url(),
            "oauth": "radius",
        }}})
        .to_string(),
    )
    .unwrap();
    let mut runtime = runtime(
        dir.path(),
        json!({"radius-dev": oauth_credential(json!({}))}),
    )
    .await;

    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            providers: Some(vec!["radius-dev".into()]),
            ..Default::default()
        })
        .await;

    assert!(result.errors.is_empty());
    let model = runtime.get_model("radius-dev", "auto").unwrap();
    assert_eq!(model.model.api, "pi-messages");
    assert_eq!(model.model.base_url, "http://localhost:8788/v1");
    assert_eq!(
        runtime.get_provider("radius-dev").unwrap().name,
        "Radius (dev)"
    );
}

#[tokio::test]
async fn requires_base_url_for_custom_radius_gateways() {
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("models.json"),
        json!({"providers": {"radius-dev": {"oauth": "radius"}}}).to_string(),
    )
    .unwrap();
    let runtime = runtime(dir.path(), json!({})).await;

    assert!(
        runtime
            .get_error()
            .unwrap()
            .contains("\"baseUrl\" is required when \"oauth\" is set")
    );
}

#[test]
fn honors_the_radius_gateway_override() {
    let with = |value: Option<&'static str>| {
        get_radius_gateway_url(&SessionEnvironment::new("/", "/", move |name| {
            (name == ENV_RADIUS_GATEWAY)
                .then_some(value)
                .flatten()
                .map(str::to_owned)
        }))
    };
    assert_eq!(with(None), "https://radius.pi.dev");
    assert_eq!(
        with(Some("http://localhost:8788/")),
        "http://localhost:8788"
    );
}
