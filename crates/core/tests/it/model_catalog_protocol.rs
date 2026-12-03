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
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::fake_http::{Response, Server};

const VERSION: &str = "1.8.0";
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

fn user_agent_version(agent: &str) -> Option<(u64, u64, u64)> {
    parse_version(agent.strip_prefix("pi/")?.split_whitespace().next()?)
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

#[tokio::test]
async fn negotiates_the_catalog_for_its_version_and_reaches_the_open_router_api() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = Server::start(move |request| {
        seen.lock().unwrap().push(request.path.clone());
        let types_typed = request.path.contains("image") || request.path.contains("classifier");
        let version = request.header("user-agent").and_then(user_agent_version);
        let Some(revision) = selected_revision(version) else {
            return Response::json(404, json!({}));
        };
        let legacy = with(
            "openai-completions",
            "https://openrouter.ai/api/v1",
            json!({}),
        );
        let mixed = with("anthropic-messages", "https://openrouter.ai/api", json!({}));
        let body = match (revision, types_typed) {
            (LEGACY_REVISION, _) => json!({MODEL_ID: legacy}),
            (_, true) => json!([with(
                "anthropic-messages",
                "https://openrouter.ai/api",
                json!({"type": "chat"})
            )]),
            _ => json!({MODEL_ID: mixed}),
        };
        Response {
            status: 200,
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("last-modified".into(), LAST_MODIFIED.into()),
                ("x-pi-model-catalog-revision".into(), revision.into()),
            ],
            body: body.to_string(),
        }
    });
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
            AppConfig::from_package_json(&json!({"name": "pi", "version": VERSION}).to_string())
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
            catalog_base_url: Some(server.url()),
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
    assert_eq!(
        *requests.lock().unwrap(),
        vec!["/api/models/providers/openrouter?types=chat%2Cimage%2Cclassifier"]
    );

    let selected = selected_revision(parse_version(VERSION)).unwrap();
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
