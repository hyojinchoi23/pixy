use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use pixy_ai::types::ModelType;
use pixy_core::{
    config::AppConfig,
    core::model_runtime::{
        CatalogRefreshOptions, ModelRuntime, ModelsRefreshOptions, SharedRefreshOptions,
        logout_shared, refresh_shared, refresh_shared_catalogs,
    },
    utils::management_http::{FetchError, FetchRequest, FetchResponse, Fetcher},
};
use pixy_identity::{EXTERNAL_CATALOG_VERSION_QUERY, PROVIDER_USER_AGENT_VERSION_PREFIX};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;

use crate::{
    fake_http::{Response, Server},
    model_catalog_refresh::{FUTURE, fake_model, has_model, runtime},
};

const PROVIDER: &str = "anthropic";

fn http_date(millis: f64) -> String {
    chrono::DateTime::from_timestamp_millis(millis as i64)
        .unwrap()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn generated_at() -> f64 {
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packages/ai/src/providers/data/.manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    chrono::DateTime::parse_from_rfc3339(manifest["generatedAt"].as_str().unwrap())
        .unwrap()
        .timestamp_millis() as f64
}

fn stored(root: &Path, provider: &str) -> Option<Value> {
    let text = fs::read_to_string(root.join("agent/models-store.json")).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    data.get(provider).cloned()
}

fn stored_ids(root: &Path, provider: &str) -> Vec<String> {
    stored(root, provider)
        .and_then(|entry| entry["models"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_owned())
        .collect()
}

fn ids(runtime: &ModelRuntime) -> Vec<String> {
    runtime
        .get_models(Some(PROVIDER))
        .iter()
        .map(|model| model.id.clone())
        .collect()
}

fn dynamic(id: &str) -> Value {
    fake_model(PROVIDER, id)
}

fn options(server: &Server, force: bool) -> CatalogRefreshOptions {
    CatalogRefreshOptions {
        force,
        catalog_base_url: Some(server.url()),
        providers: Some(vec![PROVIDER.into()]),
        ..Default::default()
    }
}

fn dated(status: u16, body: Value, last_modified: &str) -> Response {
    Response {
        status,
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("last-modified".into(), last_modified.into()),
        ],
        body: body.to_string(),
    }
}

fn sequence(responses: Vec<Response>) -> (Server, Arc<Mutex<Vec<Option<String>>>>) {
    let queue = Mutex::new(VecDeque::from(responses));
    let validators = Arc::new(Mutex::new(Vec::new()));
    let seen = validators.clone();
    let server = Server::start(move |request| {
        seen.lock()
            .unwrap()
            .push(request.header("if-none-match").map(str::to_owned));
        queue
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted response")
    });
    (server, validators)
}

async fn anthropic_runtime(dir: &TempDir) -> ModelRuntime {
    runtime(
        dir.path(),
        json!({"anthropic": {"type": "api_key", "key": "k"}}),
    )
    .await
}

#[tokio::test]
async fn parses_keyed_catalogs_sends_version_headers_observes_the_refresh_ttl_and_supports_forced_refreshes()
 {
    let dir = TempDir::new().unwrap();
    let mut runtime = anthropic_runtime(&dir).await;
    let builtin = ids(&runtime);
    let user_agents = Arc::new(Mutex::new(Vec::new()));
    let paths = Arc::new(Mutex::new(Vec::new()));
    let (agents, requested) = (user_agents.clone(), paths.clone());
    let server = Server::start(move |request| {
        agents
            .lock()
            .unwrap()
            .push(request.header("user-agent").map(str::to_owned));
        requested.lock().unwrap().push(request.path.clone());
        dated(200, json!({"dynamic": dynamic("dynamic")}), FUTURE)
    });

    for force in [false, false, true] {
        let result = runtime.refresh_catalogs(options(&server, force)).await;
        assert!(result.errors.is_empty());
    }

    let mut expected = builtin;
    expected.push("dynamic".into());
    assert_eq!(ids(&runtime), expected);
    assert_eq!(stored_ids(dir.path(), PROVIDER), vec!["dynamic"]);
    assert_eq!(server.seen().len(), 2);
    assert_eq!(
        user_agents.lock().unwrap()[0],
        Some(format!(
            "{PROVIDER_USER_AGENT_VERSION_PREFIX}{}",
            AppConfig::default().version()
        ))
    );
    assert_eq!(
        paths.lock().unwrap()[0],
        format!(
            "/api/models/providers/anthropic?types=chat%2Cimage%2Cclassifier&{EXTERNAL_CATALOG_VERSION_QUERY}=1.7.1"
        )
    );
}

#[tokio::test]
async fn overlays_image_and_classifier_models_and_drops_unknown_model_types() {
    let dir = TempDir::new().unwrap();
    let mut runtime = anthropic_runtime(&dir).await;
    let builtin = ids(&runtime);
    let body = json!({
        "chat": {"type": "chat", "id": "chat", "name": "chat", "api": "anthropic-messages",
            "provider": PROVIDER, "baseUrl": "https://example.test/v1", "reasoning": false,
            "input": ["text"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 1000, "maxTokens": 100},
        "flux": {"type": "image", "id": "flux", "name": "FLUX", "api": "openrouter-chat-images",
            "provider": PROVIDER, "baseUrl": "https://example.test/v1", "input": ["text"],
            "output": ["image"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}},
        "jev": {"type": "classifier", "id": "jev", "name": "Jev", "api": "typesafe-system-one",
            "provider": PROVIDER, "baseUrl": "https://example.test/v1", "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}, "contextWindow": 64000},
        "clip": {"type": "video", "id": "clip", "name": "clip", "api": "anthropic-messages",
            "provider": PROVIDER, "baseUrl": "https://example.test/v1", "reasoning": false,
            "input": ["text"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 1000, "maxTokens": 100},
    });
    let server = Server::start(move |_| dated(200, body.clone(), FUTURE));

    let result = runtime.refresh_catalogs(options(&server, false)).await;

    assert!(result.errors.is_empty());
    let mut expected = builtin;
    expected.push("chat".into());
    assert_eq!(ids(&runtime), expected);
    assert_eq!(
        runtime
            .get_model_of_type(ModelType::Image, PROVIDER, "flux")
            .map(|model| model.model_type()),
        Some(ModelType::Image)
    );
    assert_eq!(
        runtime
            .get_model_of_type(ModelType::Classifier, PROVIDER, "jev")
            .map(|model| model.model_type()),
        Some(ModelType::Classifier)
    );
    assert!(!has_model(&runtime, PROVIDER, "flux"));
    assert_eq!(
        stored_ids(dir.path(), PROVIDER),
        vec!["chat", "flux", "jev"]
    );
}

#[tokio::test]
async fn prefers_the_newer_of_the_generated_and_remote_catalogs() {
    let dir = TempDir::new().unwrap();
    let mut runtime = anthropic_runtime(&dir).await;
    let builtin = ids(&runtime);
    let local = generated_at();
    let newer = http_date(local + 60_000.0);
    let (server, _) = sequence(vec![
        dated(
            200,
            json!({"old": dynamic("old")}),
            &http_date(local - 60_000.0),
        ),
        dated(200, json!({"newer": dynamic("newer")}), &newer),
    ]);

    runtime.refresh_catalogs(options(&server, false)).await;
    assert_eq!(ids(&runtime), builtin);

    runtime.refresh_catalogs(options(&server, true)).await;
    let mut expected = builtin;
    expected.push("newer".into());
    assert_eq!(ids(&runtime), expected);
    let entry = stored(dir.path(), PROVIDER).unwrap();
    assert_eq!(
        entry["lastModified"].as_f64().unwrap(),
        ((local + 60_000.0) / 1000.0).floor() * 1000.0
    );
}

#[tokio::test]
async fn revalidates_a_stored_catalog_with_its_etag_and_keeps_the_overlay_on_304() {
    let dir = TempDir::new().unwrap();
    let mut runtime = anthropic_runtime(&dir).await;
    let builtin = ids(&runtime);
    let with_etag = |status, body: Value| Response {
        status,
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("last-modified".into(), FUTURE.into()),
            ("etag".into(), "\"catalog-1\"".into()),
        ],
        body: body.to_string(),
    };
    let (server, validators) = sequence(vec![
        with_etag(200, json!({"dynamic": dynamic("dynamic")})),
        with_etag(304, json!(null)),
    ]);

    runtime.refresh_catalogs(options(&server, false)).await;
    assert_eq!(validators.lock().unwrap()[0], None);
    let first = stored(dir.path(), PROVIDER).unwrap();
    assert_eq!(first["etag"], "\"catalog-1\"");

    runtime.refresh_catalogs(options(&server, true)).await;

    assert_eq!(
        validators.lock().unwrap()[1].as_deref(),
        Some("\"catalog-1\"")
    );
    let mut expected = builtin;
    expected.push("dynamic".into());
    assert_eq!(ids(&runtime), expected);
    let stored = stored(dir.path(), PROVIDER).unwrap();
    assert_eq!(stored_ids(dir.path(), PROVIDER), vec!["dynamic"]);
    assert_eq!(stored["etag"], "\"catalog-1\"");
    assert!(stored["checkedAt"].as_f64() >= first["checkedAt"].as_f64());
}

#[tokio::test]
async fn drops_a_stale_etag_when_the_overlay_becomes_unavailable() {
    let dir = TempDir::new().unwrap();
    let mut runtime = anthropic_runtime(&dir).await;
    let (server, _) = sequence(vec![
        Response {
            status: 200,
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("last-modified".into(), FUTURE.into()),
                ("etag".into(), "\"catalog-1\"".into()),
            ],
            body: json!({"dynamic": dynamic("dynamic")}).to_string(),
        },
        Response {
            status: 501,
            headers: Vec::new(),
            body: "not implemented".into(),
        },
    ]);

    runtime.refresh_catalogs(options(&server, false)).await;
    runtime.refresh_catalogs(options(&server, true)).await;

    assert!(stored(dir.path(), PROVIDER).unwrap().get("etag").is_none());
}

#[tokio::test]
async fn keeps_the_etag_and_overlay_after_a_transient_failure() {
    let dir = TempDir::new().unwrap();
    let mut runtime = anthropic_runtime(&dir).await;
    let builtin = ids(&runtime);
    let limited = || Response {
        status: 429,
        headers: Vec::new(),
        body: "rate limited".into(),
    };
    let (server, validators) = sequence(vec![
        Response {
            status: 200,
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("last-modified".into(), FUTURE.into()),
                ("etag".into(), "\"catalog-1\"".into()),
            ],
            body: json!({"dynamic": dynamic("dynamic")}).to_string(),
        },
        limited(),
        limited(),
        limited(),
        Response {
            status: 304,
            headers: vec![("etag".into(), "\"catalog-1\"".into())],
            body: String::new(),
        },
    ]);

    runtime.refresh_catalogs(options(&server, false)).await;
    let failed = runtime.refresh_catalogs(options(&server, true)).await;

    assert_eq!(failed.errors.len(), 1);
    assert!(failed.errors[0].1.message.contains("429"));
    let entry = stored(dir.path(), PROVIDER).unwrap();
    assert_eq!(entry["etag"], "\"catalog-1\"");
    assert_eq!(stored_ids(dir.path(), PROVIDER), vec!["dynamic"]);

    runtime.refresh_catalogs(options(&server, true)).await;
    assert_eq!(
        validators.lock().unwrap()[4].as_deref(),
        Some("\"catalog-1\"")
    );
    let mut expected = builtin;
    expected.push("dynamic".into());
    assert_eq!(ids(&runtime), expected);
}

struct StalledFirst {
    calls: Mutex<u32>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

fn response(body: Value) -> FetchResponse {
    FetchResponse {
        status: 200,
        headers: [
            ("content-type".to_owned(), "application/json".to_owned()),
            ("last-modified".to_owned(), FUTURE.to_owned()),
        ]
        .into_iter()
        .collect(),
        body: Box::pin(futures::stream::once(async move {
            Ok::<_, FetchError>(bytes::Bytes::from(body.to_string()))
        })),
    }
}

impl Fetcher for StalledFirst {
    fn fetch(&self, _request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, FetchError>> {
        let call = {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        Box::pin(async move {
            if call == 1 {
                self.started.notify_one();
                self.release.notified().await;
                return Ok(response(json!({"older": dynamic("older")})));
            }
            Ok(response(json!({"newer": dynamic("newer")})))
        })
    }
}

#[tokio::test]
async fn lets_a_newer_catalog_request_bypass_a_stalled_older_request_without_stale_publication() {
    let dir = TempDir::new().unwrap();
    let runtime = Arc::new(parking_lot::Mutex::new(anthropic_runtime(&dir).await));
    let builtin = ids(&runtime.lock());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let fetcher: Arc<dyn Fetcher> = Arc::new(StalledFirst {
        calls: Mutex::new(0),
        started: started.clone(),
        release: release.clone(),
    });
    let make = || CatalogRefreshOptions {
        force: true,
        providers: Some(vec![PROVIDER.into()]),
        fetcher: Some(fetcher.clone()),
        ..Default::default()
    };

    let older = {
        let runtime = runtime.clone();
        let options = make();
        tokio::spawn(async move { refresh_shared_catalogs(&runtime, options).await })
    };
    started.notified().await;
    refresh_shared_catalogs(&runtime, make()).await;
    let mut expected = builtin;
    expected.push("newer".into());
    assert_eq!(ids(&runtime.lock()), expected);

    release.notify_one();
    older.await.unwrap();

    assert_eq!(ids(&runtime.lock()), expected);
    assert_eq!(stored_ids(dir.path(), PROVIDER), vec!["newer"]);
}

#[tokio::test]
async fn fetches_the_pi_dev_catalog_without_refreshing_a_stale_oauth_login() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(
        dir.path(),
        json!({"openai-codex": {"type": "oauth", "access": "expired", "refresh": "revoked", "expires": 0}}),
    )
    .await;
    let (server, _) = sequence(vec![dated(
        200,
        json!({"dynamic": fake_model("openai-codex", "dynamic")}),
        FUTURE,
    )]);

    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            force: true,
            catalog_base_url: Some(server.url()),
            providers: Some(vec!["openai-codex".into()]),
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
    assert_eq!(server.seen().len(), 1);
    assert!(has_model(&runtime, "openai-codex", "dynamic"));
}

#[tokio::test]
async fn treats_unimplemented_pi_dev_catalog_routes_as_an_unavailable_overlay() {
    let dir = TempDir::new().unwrap();
    let mut runtime = anthropic_runtime(&dir).await;
    let builtin = ids(&runtime);
    let server = Server::start(|_| Response {
        status: 501,
        headers: Vec::new(),
        body: "not implemented".into(),
    });

    let result = runtime.refresh_catalogs(options(&server, false)).await;

    assert!(result.errors.is_empty());
    assert_eq!(ids(&runtime), builtin);
    let entry = stored(dir.path(), PROVIDER).unwrap();
    assert_eq!(entry["models"], json!([]));
    assert!(entry["checkedAt"].is_number());
    let _ = ModelsRefreshOptions::default;
}

mod personalized {
    use bytes::Bytes;
    use pixy_ai::{
        types::StreamError,
        utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
    };

    use super::*;

    const OPENROUTER: &str = "openrouter";

    fn image(id: &str, api: &str) -> Value {
        json!({"type": "image", "id": id, "name": id, "api": api, "provider": OPENROUTER,
            "baseUrl": "https://example.test/v1", "input": ["text"], "output": ["image"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}})
    }

    struct Reply(u16);

    impl Fetch for Reply {
        fn fetch<'a>(
            &'a self,
            _request: &'a HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
            let status = self.0;
            Box::pin(async move {
                Ok(HttpResponse {
                    info: HttpResponseInfo {
                        status,
                        headers: Default::default(),
                    },
                    body: Some(Box::pin(futures::stream::once(async {
                        Ok(Bytes::from_static(b"{}"))
                    }))),
                })
            })
        }
    }

    async fn runtime_with(dir: &TempDir, store: Option<Value>) -> ModelRuntime {
        let agent = dir.path().join("agent");
        fs::create_dir_all(&agent).unwrap();
        fs::write(
            agent.join("models.json"),
            json!({"providers": {"openrouter": {"baseUrl": "https://openrouter.example/api/v1"}}})
                .to_string(),
        )
        .unwrap();
        if let Some(store) = store {
            fs::write(agent.join("models-store.json"), store.to_string()).unwrap();
        }
        runtime(
            dir.path(),
            json!({"openrouter": {"type": "api_key", "key": "k"}}),
        )
        .await
    }

    fn chat_ids(runtime: &ModelRuntime) -> Vec<String> {
        runtime
            .get_models(Some(OPENROUTER))
            .iter()
            .map(|model| model.id.clone())
            .collect()
    }

    fn api_of(runtime: &ModelRuntime, id: &str) -> String {
        runtime
            .get_model_of_type(ModelType::Image, OPENROUTER, id)
            .map(|model| model.to_value()["api"].as_str().unwrap().to_owned())
            .unwrap()
    }

    fn catalog(server: &Server, fetch: Reply) -> CatalogRefreshOptions {
        CatalogRefreshOptions {
            providers: Some(vec![OPENROUTER.into()]),
            catalog_base_url: Some(server.url()),
            provider_fetch: Some(Arc::new(fetch)),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn keeps_the_saved_list_and_saves_nothing_when_personalization_fails() {
        let dir = TempDir::new().unwrap();
        let saved =
            json!({OPENROUTER: {"models": [fake_model(OPENROUTER, "allowed")], "checkedAt": 1}});
        let mut runtime = runtime_with(&dir, Some(saved.clone())).await;
        let server = Server::start(|_| Response::json(404, json!({})));

        let result = runtime.refresh_catalogs(catalog(&server, Reply(500))).await;

        assert_eq!(result.errors.len(), 1);
        assert!(
            result.errors[0]
                .1
                .message
                .contains("OpenRouter model list request failed")
        );
        assert_eq!(chat_ids(&runtime), vec!["allowed"]);
        let after: Value = serde_json::from_str(
            &fs::read_to_string(dir.path().join("agent/models-store.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(after, saved);
    }

    #[tokio::test]
    async fn restores_a_saved_list_as_is_and_falls_back_to_the_built_in_models_only_when_it_is_empty()
     {
        let dir = TempDir::new().unwrap();
        let builtin = chat_ids(&runtime_with(&dir, None).await);
        assert!(!builtin.is_empty());

        let empty = TempDir::new().unwrap();
        let restored = runtime_with(
            &empty,
            Some(json!({OPENROUTER: {"models": [], "checkedAt": 1}})),
        )
        .await;
        assert_eq!(chat_ids(&restored), builtin);

        let images_only = TempDir::new().unwrap();
        let restored = runtime_with(
            &images_only,
            Some(json!({OPENROUTER: {"models": [image("image", "openrouter-chat-images")], "checkedAt": 1}})),
        )
        .await;
        assert!(chat_ids(&restored).is_empty());
        assert_eq!(
            restored
                .get_models_of_type(ModelType::Image, Some(OPENROUTER))
                .iter()
                .map(|model| model.id().to_owned())
                .collect::<Vec<_>>(),
            vec!["image"]
        );
    }

    #[tokio::test]
    async fn restores_image_models_saved_by_pi_1_7_0_with_the_chat_completions_image_api() {
        let dir = TempDir::new().unwrap();
        let runtime = runtime_with(
            &dir,
            Some(json!({OPENROUTER: {"models": [
                fake_model(OPENROUTER, "allowed"),
                image("image", "openrouter-images"),
            ], "checkedAt": 1}})),
        )
        .await;

        assert_eq!(chat_ids(&runtime), vec!["allowed"]);
        assert_eq!(api_of(&runtime, "image"), "openrouter-chat-images");
    }

    #[tokio::test]
    async fn restores_a_list_saved_after_the_rename_unchanged_keeping_openrouter_images_for_post_images()
     {
        let dir = TempDir::new().unwrap();
        let runtime = runtime_with(
            &dir,
            Some(json!({OPENROUTER: {"models": [
                image("image", "openrouter-chat-images"),
                image("images-endpoint", "openrouter-images"),
            ], "checkedAt": 1}})),
        )
        .await;

        assert_eq!(api_of(&runtime, "image"), "openrouter-chat-images");
        assert_eq!(api_of(&runtime, "images-endpoint"), "openrouter-images");
    }

    #[tokio::test]
    async fn migrates_a_pre_rename_remote_catalog_so_it_does_not_overwrite_chat_image_models_with_openrouter_images()
     {
        let dir = TempDir::new().unwrap();
        let mut runtime = runtime_with(&dir, None).await;
        let builtin = chat_ids(&runtime);
        let body = json!([
            fake_model(OPENROUTER, "remote"),
            image("image", "openrouter-images")
        ]);
        let server = Server::start(move |_| dated(200, body.clone(), FUTURE));

        let result = runtime.refresh_catalogs(catalog(&server, Reply(404))).await;

        assert!(
            result.errors.is_empty(),
            "{:?}",
            result
                .errors
                .iter()
                .map(|e| &e.1.message)
                .collect::<Vec<_>>()
        );
        let mut expected = builtin;
        expected.push("remote".into());
        assert_eq!(chat_ids(&runtime), expected);
        assert_eq!(api_of(&runtime, "image"), "openrouter-chat-images");
        let saved = stored(dir.path(), OPENROUTER).unwrap();
        let apis: Vec<&str> = saved["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|model| model["id"] == "image")
            .map(|model| model["api"].as_str().unwrap())
            .collect();
        assert_eq!(apis, vec!["openrouter-chat-images"]);
    }
}

struct StalledSecondProvider {
    first_calls: Mutex<u32>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl Fetcher for StalledSecondProvider {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, FetchError>> {
        let is_second = request.url.contains("/providers/openai");
        let call = if is_second {
            0
        } else {
            let mut calls = self.first_calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        Box::pin(async move {
            if is_second {
                self.started.notify_one();
                self.release.notified().await;
                return Ok(response(json!({"b": fake_model("openai", "b-dynamic")})));
            }
            let id = if call == 1 { "older" } else { "newer" };
            Ok(response(json!({id: dynamic(id)})))
        })
    }
}

#[tokio::test]
async fn keeps_an_older_provider_result_from_overwriting_a_newer_refresh_of_that_provider() {
    let dir = TempDir::new().unwrap();
    let runtime = Arc::new(parking_lot::Mutex::new(
        runtime(
            dir.path(),
            json!({
                "anthropic": {"type": "api_key", "key": "k"},
                "openai": {"type": "api_key", "key": "k"},
            }),
        )
        .await,
    ));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let fetcher: Arc<dyn Fetcher> = Arc::new(StalledSecondProvider {
        first_calls: Mutex::new(0),
        started: started.clone(),
        release: release.clone(),
    });
    let make = |providers: &[&str]| CatalogRefreshOptions {
        force: true,
        providers: Some(providers.iter().map(|id| (*id).to_owned()).collect()),
        fetcher: Some(fetcher.clone()),
        ..Default::default()
    };

    let both = {
        let runtime = runtime.clone();
        let options = make(&["anthropic", "openai"]);
        tokio::spawn(async move { refresh_shared_catalogs(&runtime, options).await })
    };
    started.notified().await;
    refresh_shared_catalogs(&runtime, make(&["anthropic"])).await;
    assert!(has_model(&runtime.lock(), PROVIDER, "newer"));

    release.notify_one();
    both.await.unwrap();

    let guard = runtime.lock();
    assert!(has_model(&guard, PROVIDER, "newer"));
    assert!(!has_model(&guard, PROVIDER, "older"));
    drop(guard);
    assert_eq!(stored_ids(dir.path(), PROVIDER), vec!["newer"]);
}

async fn networked_runtime(root: &Path, credentials: Value, allow_network: bool) -> ModelRuntime {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(agent.join("auth.json"), credentials.to_string()).unwrap();
    let environment = {
        let agent = agent.clone();
        pixy_core::core::session_environment::SessionEnvironment::new(
            root.join("project"),
            root,
            move |name| {
                (name == "PIXY_CODING_AGENT_DIR").then(|| agent.to_string_lossy().into_owned())
            },
        )
    };
    ModelRuntime::create(
        &environment,
        pixy_core::core::model_runtime::CreateModelRuntimeOptions {
            auth_path: Some(agent.join("auth.json")),
            models_path: pixy_core::core::model_runtime::ModelsPath::File(
                agent.join("models.json"),
            ),
            allow_model_network: allow_network,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn creates_a_runtime_that_allows_model_network_and_refreshes_it_locally() {
    let dir = TempDir::new().unwrap();
    let mut runtime = networked_runtime(dir.path(), json!({}), true).await;

    runtime
        .refresh(ModelsRefreshOptions {
            allow_network: true,
            ..Default::default()
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn keeps_the_shared_refresh_offline_when_the_runtime_disallows_model_network() {
    let dir = TempDir::new().unwrap();
    let runtime = Arc::new(parking_lot::Mutex::new(
        runtime(
            dir.path(),
            json!({"anthropic": {"type": "api_key", "key": "k"}}),
        )
        .await,
    ));
    let (server, _) = sequence(vec![dated(
        200,
        json!({"dynamic": dynamic("dynamic")}),
        FUTURE,
    )]);

    refresh_shared(
        &runtime,
        SharedRefreshOptions {
            providers: Some(vec![PROVIDER.into()]),
            allow_network: true,
            force: true,
            catalog_base_url: Some(server.url()),
            ..Default::default()
        },
    )
    .await;

    assert!(server.seen().is_empty());
    assert!(!has_model(&runtime.lock(), PROVIDER, "dynamic"));
}

#[tokio::test]
async fn refreshes_builtin_provider_catalogs_through_the_shared_refresh() {
    let dir = TempDir::new().unwrap();
    let credentials = json!({"anthropic": {"type": "api_key", "key": "k"}});
    let remote = Arc::new(parking_lot::Mutex::new(
        networked_runtime(dir.path(), credentials.clone(), true).await,
    ));
    let local = Arc::new(parking_lot::Mutex::new(
        runtime(dir.path(), credentials).await,
    ));
    let (server, _) = sequence(vec![dated(
        200,
        json!({"dynamic": dynamic("dynamic")}),
        FUTURE,
    )]);

    let result = refresh_shared(
        &remote,
        SharedRefreshOptions {
            providers: Some(vec![PROVIDER.into()]),
            allow_network: true,
            force: true,
            catalog_base_url: Some(server.url()),
            ..Default::default()
        },
    )
    .await;

    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(has_model(&remote.lock(), PROVIDER, "dynamic"));
    assert!(!has_model(&local.lock(), PROVIDER, "dynamic"));

    let result = refresh_shared(
        &local,
        SharedRefreshOptions {
            providers: Some(vec![PROVIDER.into()]),
            ..Default::default()
        },
    )
    .await;

    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(has_model(&local.lock(), PROVIDER, "dynamic"));
}

#[tokio::test]
async fn drops_a_catalog_fetched_for_the_previous_account_after_logout() {
    let dir = TempDir::new().unwrap();
    let runtime = Arc::new(parking_lot::Mutex::new(anthropic_runtime(&dir).await));
    let builtin = ids(&runtime.lock());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let fetcher: Arc<dyn Fetcher> = Arc::new(StalledFirst {
        calls: Mutex::new(0),
        started: started.clone(),
        release: release.clone(),
    });
    let older = {
        let runtime = runtime.clone();
        let options = CatalogRefreshOptions {
            force: true,
            providers: Some(vec![PROVIDER.into()]),
            fetcher: Some(fetcher.clone()),
            ..Default::default()
        };
        tokio::spawn(async move { refresh_shared_catalogs(&runtime, options).await })
    };
    started.notified().await;

    logout_shared(
        &runtime,
        PROVIDER,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    release.notify_one();
    older.await.unwrap();

    assert_eq!(ids(&runtime.lock()), builtin);
    assert!(stored_ids(dir.path(), PROVIDER).is_empty());
}
