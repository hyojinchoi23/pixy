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
