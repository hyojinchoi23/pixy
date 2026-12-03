use std::{path::Path, sync::Arc};

use pixy_ai::types::SimpleStreamOptions;
use pixy_core::core::{
    auth_storage::{AuthStorage, AuthStorageContext},
    model_resolver::{ResolveCliModelOptions, resolve_cli_model},
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, StreamApi},
    models_store::InMemoryCodingAgentModelsStore,
    session_environment::SessionEnvironment,
    settings_manager::SettingsManager,
};

#[tokio::test]
async fn recorded_hello_cases_select_the_original_models_and_transport() {
    let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../rust/app-cases");
    for (api, stream) in [
        ("anthropic-messages", StreamApi::AnthropicMessages),
        ("openai-completions", StreamApi::OpenAICompletions),
        ("openai-responses", StreamApi::OpenAIResponses),
        ("openai-codex-responses", StreamApi::OpenAICodexResponses),
    ] {
        let fixture = cases.join(format!("print-{api}-hello.in"));
        let home = fixture.join("home");
        let agent = home.join(".pixy/agent");
        let env = SessionEnvironment::new(fixture.join("cwd"), home, |_| None);
        let runtime = ModelRuntime::create(
            &env,
            CreateModelRuntimeOptions {
                models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
                credentials: Some(Arc::new(
                    AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
                )),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let settings = SettingsManager::create(&env, Some(&agent), Default::default()).unwrap();
        let selection = resolve_cli_model(
            &runtime,
            ResolveCliModelOptions {
                cli_model: Some("mock/mock-1"),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        let request = runtime
            .prepare_request(
                selection.model,
                SimpleStreamOptions::default(),
                Some(&settings),
                None,
            )
            .await
            .unwrap();
        assert_eq!(request.api, stream);
        assert_eq!(request.model.api, api);
        assert_eq!(request.model.provider, "mock");
        assert_eq!(request.model.id, "mock-1");
        assert_eq!(request.model.name, "Mock 1");
        assert_eq!(request.model.max_tokens, 4096);
        assert_eq!(request.model.context_window, 128000);
        assert_eq!(request.model.base_url, "http://127.0.0.1:47431/s/hello");
        assert_eq!(request.options.stream.transport.as_deref(), Some("sse"));
        assert!(request.options.stream.api_key.is_some());
    }
}

#[tokio::test]
async fn relative_model_configs_and_request_environment_are_session_scoped() {
    use pixy_core::core::model_runtime::ModelsPath;
    use std::fs;
    use tempfile::tempdir;

    let root = tempdir().unwrap();
    let mut sessions = Vec::new();
    for (provider, token) in [("one", "first-key"), ("two", "second-key")] {
        let cwd = root.path().join(provider);
        fs::create_dir(&cwd).unwrap();
        let models = concat!(
            "\u{feff}{\n",
            concat!("  /", "/ a config comment\n"),
            "  \"providers\": { \"PROVIDER\": { \"baseUrl\": \"https://example.test/v1\", ",
            "\"api\": \"openai-completions\", \"apiKey\": \"$TOKEN\", ",
            "\"models\": [{\"id\": \"local\",}],},},\n",
            "}\n",
        )
        .replace("PROVIDER", provider);
        fs::write(cwd.join("models.json"), models).unwrap();
        let env = SessionEnvironment::new(&cwd, &cwd, move |name| {
            (name == "TOKEN").then(|| token.to_owned())
        });
        let runtime = ModelRuntime::create(
            &env,
            CreateModelRuntimeOptions {
                models_path: ModelsPath::File("models.json".into()),
                builtin_models: Some(Vec::new()),
                credentials: Some(Arc::new(
                    AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
                )),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(runtime.get_error().is_none());
        sessions.push((runtime, provider, token));
    }
    for (runtime, provider, expected) in &sessions {
        let model = runtime.get_model(provider, "local").unwrap();
        assert_eq!(model.base_url, "https://example.test/v1");
        let auth = runtime
            .get_model_auth(&model, Default::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(auth.auth.api_key.as_deref(), Some(*expected));
        let other = if *provider == "one" { "two" } else { "one" };
        assert!(runtime.get_model(other, "local").is_none());
    }
}

#[tokio::test]
async fn builtin_catalog_is_shared_but_session_overrides_stay_session_scoped() {
    use pixy_core::core::{model_runtime::ModelsPath, provider_composer::ProviderConfigInput};
    use std::fs;

    async fn runtime(cwd: &Path, models: Option<&str>) -> ModelRuntime {
        if let Some(models) = models {
            fs::write(cwd.join("models.json"), models).unwrap();
        }
        let env = SessionEnvironment::new(cwd, cwd, |_| None);
        ModelRuntime::create(
            &env,
            CreateModelRuntimeOptions {
                models_path: ModelsPath::File("models.json".into()),
                models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
                credentials: Some(Arc::new(
                    AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
                )),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    let root = tempfile::tempdir().unwrap();
    let (dir_a, dir_b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&dir_a).unwrap();
    fs::create_dir(&dir_b).unwrap();
    let mut a = runtime(
        &dir_a,
        Some(r#"{"providers":{"anthropic":{"baseUrl":"https://override.test/a"}}}"#),
    )
    .await;
    let b = runtime(&dir_b, None).await;
    let before: Vec<String> = b
        .get_models(None)
        .iter()
        .map(|model| serde_json::to_string(model).unwrap())
        .collect();
    assert!(before.len() > 1000);

    let anthropic_a = a.get_models(Some("anthropic"));
    assert!(!anthropic_a.is_empty());
    assert!(
        anthropic_a
            .iter()
            .all(|model| model.base_url == "https://override.test/a")
    );
    let anthropic_b = b.get_models(Some("anthropic"));
    assert!(!anthropic_b.is_empty());
    assert!(
        anthropic_b
            .iter()
            .all(|model| model.base_url != "https://override.test/a")
    );
    assert_eq!(anthropic_a.len(), anthropic_b.len());
    assert!(
        anthropic_a
            .iter()
            .zip(&anthropic_b)
            .all(|(a, b)| !Arc::ptr_eq(a, b))
    );
    let openai_ids_before: Vec<String> = a
        .get_models(Some("openai"))
        .iter()
        .map(|model| model.id.clone())
        .collect();
    assert!(!openai_ids_before.is_empty());

    a.register_provider(
        "openai",
        ProviderConfigInput {
            base_url: Some("https://extension.test/openai".to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    let openai_a = a.get_models(Some("openai"));
    let openai_ids_after: Vec<String> = openai_a.iter().map(|model| model.id.clone()).collect();
    assert_eq!(openai_ids_before, openai_ids_after);
    assert!(
        openai_a
            .iter()
            .all(|model| model.base_url == "https://extension.test/openai")
    );

    let after: Vec<String> = b
        .get_models(None)
        .iter()
        .map(|model| serde_json::to_string(model).unwrap())
        .collect();
    assert_eq!(before, after);
    let c = runtime(&dir_b, None).await;
    let fresh: Vec<String> = c
        .get_models(None)
        .iter()
        .map(|model| serde_json::to_string(model).unwrap())
        .collect();
    assert_eq!(before, fresh);
    let (b_models, c_models) = (b.get_models(None), c.get_models(None));
    assert_eq!(b_models.len(), c_models.len());
    assert!(
        b_models
            .iter()
            .zip(&c_models)
            .all(|(b, c)| Arc::ptr_eq(b, c))
    );
}

#[tokio::test]
async fn bedrock_and_vertex_use_provider_auth_and_carry_the_session_working_dir() {
    let cwd = tempfile::tempdir().unwrap();
    let env = SessionEnvironment::new(cwd.path(), cwd.path(), |name| match name {
        "AWS_PROFILE" => Some("dev".to_owned()),
        "AWS_ROLE_ARN" => Some("arn:aws:iam::1:role/pod".to_owned()),
        "GOOGLE_CLOUD_PROJECT" => Some("test-project".to_owned()),
        "GOOGLE_CLOUD_LOCATION" => Some("us-central1".to_owned()),
        "GOOGLE_APPLICATION_CREDENTIALS" => Some("creds/adc.json".to_owned()),
        _ => None,
    });
    std::fs::create_dir_all(cwd.path().join("creds")).unwrap();
    std::fs::write(cwd.path().join("creds/adc.json"), "{}").unwrap();
    let runtime = ModelRuntime::create(
        &env,
        CreateModelRuntimeOptions {
            models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for provider in ["amazon-bedrock", "google-vertex"] {
        let model = runtime
            .get_models(Some(provider))
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("{provider} model"));
        let request = runtime
            .prepare_request(model, SimpleStreamOptions::default(), None, None)
            .await
            .unwrap();
        assert_eq!(
            request.options.stream.working_dir.as_deref(),
            Some(cwd.path()),
            "{provider}"
        );
        let session = &request.options.stream.session_env;
        if provider == "amazon-bedrock" {
            assert_eq!(session.get("AWS_PROFILE").map(String::as_str), Some("dev"));
            assert!(session.contains_key("AWS_ROLE_ARN"));
        } else {
            assert_eq!(
                session
                    .get("GOOGLE_APPLICATION_CREDENTIALS")
                    .map(String::as_str),
                Some("creds/adc.json")
            );
            assert_eq!(
                session.get("GOOGLE_CLOUD_PROJECT").map(String::as_str),
                Some("test-project")
            );
        }
    }
}

struct RoutedFetch {
    requests: std::sync::Mutex<Vec<pixy_ai::utils::http::HttpRequest>>,
    route: fn(&str) -> (u16, String),
}

impl pixy_ai::utils::http::Fetch for RoutedFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a pixy_ai::utils::http::HttpRequest,
    ) -> futures::future::BoxFuture<
        'a,
        Result<pixy_ai::utils::http::HttpResponse, pixy_ai::types::StreamError>,
    > {
        self.requests.lock().unwrap().push(request.clone());
        let (status, body) = (self.route)(&request.url);
        Box::pin(async move {
            Ok(pixy_ai::utils::http::HttpResponse {
                info: pixy_ai::utils::http::HttpResponseInfo {
                    status,
                    headers: Default::default(),
                },
                body: Some(Box::pin(futures::stream::once(async move {
                    Ok(bytes::Bytes::from(body))
                }))),
            })
        })
    }
}

async fn catalog_request(
    provider: &str,
    env_pairs: Vec<(String, String)>,
    cwd: &Path,
    credentials: Vec<(String, pixy_ai::auth::types::Credential)>,
    route: fn(&str) -> (u16, String),
) -> (serde_json::Value, Vec<pixy_ai::utils::http::HttpRequest>) {
    let env = SessionEnvironment::new(cwd, cwd, move |name| {
        env_pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    });
    let runtime = ModelRuntime::create(
        &env,
        CreateModelRuntimeOptions {
            models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
            credentials: Some(Arc::new(
                AuthStorage::in_memory(credentials, AuthStorageContext::empty()).unwrap(),
            )),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let model = runtime
        .get_models(Some(provider))
        .into_iter()
        .next()
        .unwrap();
    let fetch = Arc::new(RoutedFetch {
        requests: Default::default(),
        route,
    });
    let mut options = SimpleStreamOptions::default();
    options.stream.fetch = Some(fetch.clone());
    let request = runtime
        .prepare_request(model, options, None, None)
        .await
        .unwrap();
    let context = pixy_ai::utils::transcript::normalize_context(pixy_ai::types::Context {
        messages: vec![
            serde_json::from_value(
                serde_json::json!({"role": "user", "content": "hi", "timestamp": 1}),
            )
            .unwrap(),
        ],
        system_prompt: None,
        tools: vec![],
    });
    let stream = request.start(context).unwrap();
    let result = stream.result().await.unwrap();
    let wire = serde_json::to_value(&result).unwrap();
    let requests = fetch.requests.lock().unwrap().clone();
    (wire, requests)
}

#[tokio::test]
async fn vertex_catalog_requests_reach_the_metadata_server_without_a_credentials_file() {
    let cwd = tempfile::tempdir().unwrap();
    let (message, requests) = catalog_request(
        "google-vertex",
        vec![
            ("GOOGLE_CLOUD_PROJECT".into(), "test-project".into()),
            ("GOOGLE_CLOUD_LOCATION".into(), "us-central1".into()),
            ("GCE_METADATA_HOST".into(), "127.0.0.1:9".into()),
        ],
        cwd.path(),
        Vec::new(),
        |url| {
            if url.contains("computeMetadata") {
                (200, r#"{"access_token":"gce-token","expires_in":3000}"#.into())
            } else {
                (
                    200,
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1,\"totalTokenCount\":2}}\n\n".into(),
                )
            }
        },
    )
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    assert!(
        requests[0]
            .url
            .starts_with("http://127.0.0.1:9/computeMetadata/")
    );
    assert_eq!(requests[1].headers["authorization"], "Bearer gce-token");
}

#[tokio::test]
async fn stored_bedrock_profiles_can_assume_roles_from_session_environment_keys() {
    let cwd = tempfile::tempdir().unwrap();
    std::fs::write(
        cwd.path().join("config"),
        "[profile app]\nrole_arn = arn:aws:iam::1:role/app\ncredential_source = Environment\nregion = us-east-1\n",
    )
    .unwrap();
    let stored = pixy_ai::auth::types::Credential::ApiKey(pixy_ai::auth::types::ApiKeyCredential {
        key: None,
        env: Some(
            [("AWS_PROFILE".to_owned(), "app".to_owned())]
                .into_iter()
                .collect(),
        ),
    });
    let config = cwd.path().join("config").to_string_lossy().into_owned();
    let (_, requests) = catalog_request(
        "amazon-bedrock",
        vec![
            ("AWS_ACCESS_KEY_ID".into(), "SESSIONKEY".into()),
            ("AWS_SECRET_ACCESS_KEY".into(), "sessionsecret".into()),
            ("AWS_CONFIG_FILE".into(), config),
            ("AWS_REGION".into(), "us-east-1".into()),
        ],
        cwd.path(),
        vec![("amazon-bedrock".into(), stored)],
        |url| {
            if url.contains("sts.") {
                (200, "<R><Credentials><AccessKeyId>ASIAROLE</AccessKeyId><SecretAccessKey>s</SecretAccessKey><SessionToken>t</SessionToken></Credentials></R>".into())
            } else {
                (500, String::new())
            }
        },
    )
    .await;
    assert!(requests[0].url.contains("sts."), "{:?}", requests[0].url);
    assert!(requests[0].headers["authorization"].contains("Credential=SESSIONKEY/"));
    assert!(requests[1].headers["authorization"].contains("Credential=ASIAROLE/"));
}
