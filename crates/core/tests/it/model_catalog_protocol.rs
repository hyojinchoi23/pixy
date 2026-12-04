use std::{
    fs,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use futures::future::BoxFuture;
use pixy_ai::{
    types::{SimpleStreamOptions, StreamError, TranscriptContext},
    utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
};
use pixy_core::{
    config::AppConfig,
    core::{
        model_runtime::{
            CatalogRefreshOptions, CreateModelRuntimeOptions, ModelRuntime, ModelsPath,
        },
        session_environment::SessionEnvironment,
    },
    utils::management_http::{FetchError, FetchRequest, FetchResponse, Fetcher},
};
use pixy_identity::{
    APP_PACKAGE_NAME, EXTERNAL_CATALOG_VERSION_QUERY, PROVIDER_USER_AGENT_VERSION_PREFIX,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const VERSION: &str = "0.42.0";
const LEGACY_REVISION: &str = "sha256-aaaa";
const MIXED_API_REVISION: &str = "sha256-bbbb";
const MODEL_ID: &str = "anthropic/claude-sonnet-5";
const LAST_MODIFIED: &str = "Fri, 01 Jan 2100 00:00:00 GMT";

fn common_model() -> Value {
    json!({
        "id": MODEL_ID, "name": "Claude Sonnet 5", "provider": "openrouter", "reasoning": true,
        "input": ["text"],
        "cost": {"input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75},
        "contextWindow": 200000, "maxTokens": 64000,
    })
}

fn with(api: &str, base_url: &str, extra: Value) -> Value {
    let mut model = common_model();
    model["api"] = json!(api);
    model["baseUrl"] = json!(base_url);
    if let Some(extra) = extra.as_object() {
        model.as_object_mut().unwrap().extend(extra.clone());
    }
    model
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().split('.').map(|part| part.parse::<u64>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

fn selected_revision(version: Option<(u64, u64, u64)>) -> Option<&'static str> {
    let catalogs = [("0.80.7", LEGACY_REVISION), ("0.85.0", MIXED_API_REVISION)];
    let Some(requested) = version else {
        return Some(MIXED_API_REVISION);
    };
    catalogs
        .iter()
        .filter(|(minimum, _)| parse_version(minimum).unwrap() <= requested)
        .max_by_key(|(minimum, _)| parse_version(minimum).unwrap())
        .map(|(_, revision)| *revision)
}

struct Capture(Mutex<Vec<String>>, u16);

impl Fetch for Capture {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.0.lock().unwrap().push(request.url.clone());
        Box::pin(async {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: self.1,
                    headers: Default::default(),
                },
                body: Some(Box::pin(futures::stream::once(async {
                    Ok(Bytes::from_static(b"{}"))
                }))),
            })
        })
    }
}

#[derive(Default)]
struct CatalogFetch(Mutex<Vec<FetchRequest>>);

impl Fetcher for CatalogFetch {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, FetchError>> {
        let url = reqwest::Url::parse(&request.url).unwrap();
        let types_typed = url.query_pairs().any(|(key, value)| {
            key == "types"
                && value
                    .split(',')
                    .any(|kind| matches!(kind, "image" | "classifier"))
        });
        let version = url
            .query_pairs()
            .find(|(key, _)| key == EXTERNAL_CATALOG_VERSION_QUERY)
            .and_then(|(_, value)| parse_version(&value));
        self.0.lock().unwrap().push(request);
        let revision = selected_revision(version);
        let legacy = with(
            "openai-completions",
            "https://openrouter.ai/api/v1",
            json!({}),
        );
        let mixed = with("anthropic-messages", "https://openrouter.ai/api", json!({}));
        let body = match (revision, types_typed) {
            (None, _) => json!({}),
            (Some(LEGACY_REVISION), _) => json!({MODEL_ID: legacy}),
            (Some(_), true) => json!([with(
                "anthropic-messages",
                "https://openrouter.ai/api",
                json!({"type": "chat"})
            )]),
            (Some(_), false) => json!({MODEL_ID: mixed}),
        };
        Box::pin(async move {
            Ok(FetchResponse {
                status: if revision.is_some() { 200 } else { 404 },
                headers: [
                    ("content-type".into(), "application/json".into()),
                    ("last-modified".into(), LAST_MODIFIED.into()),
                ]
                .into(),
                body: Box::pin(futures::stream::once(async move {
                    Ok(Bytes::from(body.to_string()))
                })),
            })
        })
    }
}

#[tokio::test]
async fn negotiates_the_catalog_for_its_version_and_reaches_the_open_router_api() {
    let fetcher = Arc::new(CatalogFetch::default());
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("auth.json"),
        json!({"openrouter": {"type": "api_key", "key": "test-key"}}).to_string(),
    )
    .unwrap();
    let environment = {
        let agent = agent.clone();
        SessionEnvironment::new(dir.path().join("project"), dir.path(), move |name| {
            (name == "PIXY_CODING_AGENT_DIR").then(|| agent.to_string_lossy().into_owned())
        })
        .with_app_config(
            AppConfig::from_package_json(
                &json!({"name": APP_PACKAGE_NAME, "version": VERSION}).to_string(),
            )
            .unwrap(),
        )
    };
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            auth_path: Some(agent.join("auth.json")),
            models_path: ModelsPath::Disabled,
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let refresh = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            force: true,
            catalog_base_url: Some(format!(
                "https://catalog.example?{EXTERNAL_CATALOG_VERSION_QUERY}=0.80.7&source=test"
            )),
            fetcher: Some(fetcher.clone()),
            providers: Some(vec!["openrouter".into()]),
            provider_fetch: Some(Arc::new(Capture(Mutex::new(Vec::new()), 404))),
            ..Default::default()
        })
        .await;
    assert!(
        refresh.errors.is_empty(),
        "{:?}",
        refresh
            .errors
            .iter()
            .map(|e| &e.1.message)
            .collect::<Vec<_>>()
    );
    {
        let requests = fetcher.0.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].url,
            format!(
                "https://catalog.example/api/models/providers/openrouter?source=test&types=chat%2Cimage%2Cclassifier&{EXTERNAL_CATALOG_VERSION_QUERY}=1.7.1"
            )
        );
        assert!(requests[0].headers.contains(&(
            "User-Agent".into(),
            format!(
                "{PROVIDER_USER_AGENT_VERSION_PREFIX}{}",
                AppConfig::default().version()
            )
        )));
    }

    let selected = selected_revision(parse_version("1.7.1")).unwrap();
    let (api, base_url) = if selected == LEGACY_REVISION {
        ("openai-completions", "https://openrouter.ai/api/v1")
    } else {
        ("anthropic-messages", "https://openrouter.ai/api")
    };
    let model = runtime.get_model("openrouter", MODEL_ID).expect("model");
    assert_eq!(model.api, api);
    assert_eq!(model.base_url, base_url);

    let capture = Arc::new(Capture(Mutex::new(Vec::new()), 400));
    let mut options = SimpleStreamOptions::default();
    options.stream.fetch = Some(capture.clone() as Arc<dyn Fetch>);
    options.stream.api_key = Some("test-key".into());
    options.stream.max_retries = 0;
    let stream = runtime
        .stream_simple(model, TranscriptContext::default(), options, None, None)
        .await;
    let _ = stream.result().await;
    let urls = capture.0.lock().unwrap().clone();
    assert_eq!(urls.len(), 1, "{urls:?}");
    let path = reqwest::Url::parse(&urls[0]).unwrap().path().to_owned();
    assert_eq!(
        path,
        if api == "anthropic-messages" {
            "/api/v1/messages"
        } else {
            "/api/v1/chat/completions"
        }
    );
}
