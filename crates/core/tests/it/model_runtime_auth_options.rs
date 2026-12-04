use crate::support;

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use parking_lot::Mutex;
use pixy_ai::{
    auth::{
        resolve::AuthResolutionOverrides,
        types::{
            ApiKeyCredential, AuthError, AuthErrorKind, AuthFuture, AuthOperationOptions,
            Credential, CredentialInfo, CredentialStore, CredentialUpdate,
        },
    },
    types::{CacheRetention, ProviderHeaders, SimpleStreamOptions, StreamError, TranscriptContext},
};
use pixy_core::core::{
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    provider_composer::ProviderConfigInput,
    session_environment::SessionEnvironment,
};
use pixy_identity::ENV_CACHE_RETENTION;
use serde_json::json;
use support::{TestOAuth, environment, model, model_value, provider_config, runtime, storage};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn accepts_a_pixy_ai_credential_store() {
    let dir = tempdir().unwrap();
    let credentials = storage([]);
    credentials
        .modify(
            "anthropic",
            Box::new(|_| {
                Box::pin(async {
                    Ok(Some(Credential::ApiKey(ApiKeyCredential {
                        key: Some("stored-key".into()),
                        env: None,
                    })))
                })
            }),
            Default::default(),
        )
        .await
        .unwrap();
    let runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(vec![model(model_value("anthropic", "test-model"))]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        runtime
            .get_auth("anthropic", Default::default())
            .await
            .unwrap()
            .unwrap()
            .auth
            .api_key
            .as_deref(),
        Some("stored-key")
    );
}

struct ReadMeter {
    base: Arc<dyn CredentialStore>,
    reads: Mutex<Vec<String>>,
    fail: AtomicBool,
}

impl CredentialStore for ReadMeter {
    fn read<'a>(
        &'a self,
        id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            self.reads.lock().push(id.to_owned());
            if self.fail.load(Ordering::Relaxed) {
                return Err(AuthError::new(
                    AuthErrorKind::Io,
                    format!("read failed for {id}"),
                ));
            }
            self.base.read(id, options).await
        })
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        self.base.list(options)
    }

    fn modify<'a>(
        &'a self,
        id: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.base.modify(id, update, options)
    }

    fn delete<'a>(&'a self, id: &'a str, options: AuthOperationOptions) -> AuthFuture<'a, ()> {
        self.base.delete(id, options)
    }
}

#[tokio::test]
async fn scopes_provider_availability_reads_and_records_refresh_failures() {
    let dir = tempdir().unwrap();
    let credentials = Arc::new(ReadMeter {
        base: storage([]),
        reads: Mutex::default(),
        fail: AtomicBool::new(false),
    });
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials.clone()),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(
                [("anthropic", "test-model"), ("openai", "test-openai")]
                    .into_iter()
                    .map(|(provider, id)| model(model_value(provider, id)))
                    .collect(),
            ),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    credentials.reads.lock().clear();
    runtime
        .get_available(Some("anthropic"), Default::default())
        .await
        .unwrap();
    let providers: std::collections::HashSet<_> =
        credentials.reads.lock().iter().cloned().collect();
    assert_eq!(providers, ["anthropic".to_owned()].into());

    credentials.fail.store(true, Ordering::Relaxed);
    let error = runtime
        .get_available(Some("anthropic"), Default::default())
        .await
        .unwrap_err();
    assert!(
        error
            .message
            .contains("Credential store read failed for anthropic")
    );
    assert!(
        runtime
            .get_error()
            .unwrap()
            .contains("Availability refresh: Credential store read failed for anthropic")
    );
    credentials.fail.store(false, Ordering::Relaxed);
    runtime
        .get_available(None, Default::default())
        .await
        .unwrap();
    assert!(runtime.get_error().is_none());
}

#[tokio::test]
async fn constructs_api_key_method_for_extension_provider() {
    let dir = tempdir().unwrap();
    let mut runtime = runtime(&environment(dir.path(), []), None, Some(Vec::new())).await;
    let mut config = provider_config(
        "https://example.test/v1",
        "openai-completions",
        &["extension-model"],
    );
    config.name = Some("Extension API Key".into());
    config.api_key = Some("$EXTENSION_TEST_API_KEY".into());
    runtime
        .register_provider("extension-api-key", config)
        .unwrap();
    let provider = runtime.get_provider("extension-api-key").unwrap();
    assert_eq!(provider.id, "extension-api-key");
    assert_eq!(provider.name, "Extension API Key");
    assert_eq!(provider.auth.api_key.as_ref().unwrap().name(), "API key");
    assert!(provider.auth.oauth.is_none());
}

#[tokio::test]
async fn resolves_configured_auth_from_request_scoped_environment() {
    let dir = tempdir().unwrap();
    let mut runtime = runtime(&environment(dir.path(), []), None, Some(Vec::new())).await;
    let mut config = provider_config(
        "https://example.test/v1",
        "openai-completions",
        &["request-env-model"],
    );
    config.api_key = Some("$REQUEST_SCOPED_API_KEY".into());
    config.headers = Some([("x-request-value".into(), "$REQUEST_SCOPED_HEADER".into())].into());
    runtime
        .register_provider("request-env-provider", config)
        .unwrap();
    let env = [
        ("REQUEST_SCOPED_API_KEY".into(), "request-key".into()),
        ("REQUEST_SCOPED_HEADER".into(), "request-header".into()),
    ]
    .into();
    let auth = runtime
        .get_auth(
            "request-env-provider",
            AuthResolutionOverrides {
                env: Some(&env),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(auth.auth.api_key.as_deref(), Some("request-key"));
    assert_eq!(
        json!(auth.auth.headers),
        json!({"x-request-value":"request-header"})
    );
    assert!(auth.auth.base_url.is_none());
}

#[tokio::test]
async fn prepares_cache_retention_from_session_environment_with_request_overrides() {
    let dir = tempdir().unwrap();
    let env = SessionEnvironment::new(dir.path(), dir.path(), |name| {
        (name == ENV_CACHE_RETENTION).then(|| "long".into())
    });
    let mut runtime = runtime(&env, None, Some(Vec::new())).await;
    let mut config = provider_config(
        "https://example.test/v1",
        "openai-completions",
        &["cache-model"],
    );
    config.api_key = Some("test-key".into());
    runtime.register_provider("cache-provider", config).unwrap();
    let model = runtime.get_model("cache-provider", "cache-model").unwrap();

    for (explicit, request_env, expected) in [
        (None, None, Some(CacheRetention::Long)),
        (None, Some("short"), None),
        (
            Some(CacheRetention::None),
            Some("long"),
            Some(CacheRetention::None),
        ),
    ] {
        let mut options = SimpleStreamOptions::default();
        options.stream.cache_retention = explicit;
        if let Some(value) = request_env {
            options
                .stream
                .env
                .insert(ENV_CACHE_RETENTION.into(), value.into());
        }
        let prepared = runtime
            .prepare_request_untransformed(model.clone(), options, None)
            .await
            .unwrap();
        assert_eq!(prepared.options.stream.cache_retention, expected);
    }
}

fn capture(
    headers: &Arc<Mutex<Option<ProviderHeaders>>>,
) -> Arc<pixy_core::core::provider_composer::ProviderStream> {
    let captured = headers.clone();
    Arc::new(move |_, _, options| {
        *captured.lock() = Some(options.stream.headers);
        Err(StreamError::new("captured"))
    })
}

#[tokio::test]
async fn explicit_authorization_overrides_auth_header_case_insensitively() {
    let dir = tempdir().unwrap();
    let mut runtime = runtime(&environment(dir.path(), []), None, Some(Vec::new())).await;
    let headers = Arc::new(Mutex::new(None));
    let mut config = provider_config(
        "https://example.test/v1",
        "openai-completions",
        &["auth-header-model"],
    );
    config.api_key = Some("generated-key".into());
    config.auth_header = Some(true);
    config.stream_simple = Some(capture(&headers));
    runtime
        .register_provider("auth-header-provider", config)
        .unwrap();
    let model = runtime
        .get_model("auth-header-provider", "auth-header-model")
        .unwrap();
    let mut options = SimpleStreamOptions::default();
    options
        .stream
        .headers
        .insert("authorization".into(), Some("Explicit token".into()));
    runtime
        .stream_simple(
            model,
            TranscriptContext {
                messages: Vec::new(),
            },
            options,
            None,
            None,
        )
        .await
        .result()
        .await
        .unwrap();
    assert_eq!(
        json!(*headers.lock()),
        json!({"authorization":"Explicit token"})
    );
}

#[tokio::test]
async fn transforms_fully_assembled_headers_once() {
    let dir = tempdir().unwrap();
    let mut runtime = runtime(&environment(dir.path(), []), None, Some(Vec::new())).await;
    let headers = Arc::new(Mutex::new(None));
    let mut config = provider_config(
        "https://example.test/v1",
        "openai-completions",
        &["header-model"],
    );
    config.api_key = Some("generated-key".into());
    config.auth_header = Some(true);
    config.headers = Some([("x-provider".into(), "provider".into())].into());
    config.models.as_mut().unwrap()[0].fields.headers =
        Some([("x-model".into(), "model".into())].into());
    config.stream_simple = Some(capture(&headers));
    runtime
        .register_provider("header-provider", config)
        .unwrap();
    let model = runtime
        .get_model("header-provider", "header-model")
        .unwrap();
    let mut options = SimpleStreamOptions::default();
    options
        .stream
        .headers
        .insert("x-explicit".into(), Some("explicit".into()));
    let transforms = Arc::new(AtomicUsize::new(0));
    let transform_count = transforms.clone();
    let transform = move |mut headers: ProviderHeaders| -> futures::future::BoxFuture<
        'static,
        Result<ProviderHeaders, StreamError>,
    > {
        transform_count.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            assert_eq!(
                json!(headers),
                json!({
                    "Authorization":"Bearer generated-key", "x-provider":"provider",
                    "x-model":"model", "x-explicit":"explicit"
                })
            );
            headers.insert("x-transformed".into(), Some("yes".into()));
            Ok(headers)
        })
    };
    runtime
        .stream_simple(
            model,
            TranscriptContext {
                messages: Vec::new(),
            },
            options,
            None,
            Some(&transform),
        )
        .await
        .result()
        .await
        .unwrap();
    assert_eq!(transforms.load(Ordering::Relaxed), 1);
    assert_eq!(
        json!(*headers.lock()),
        json!({
            "Authorization":"Bearer generated-key", "x-provider":"provider", "x-model":"model",
            "x-explicit":"explicit", "x-transformed":"yes"
        })
    );
}

#[tokio::test]
async fn request_cancellation_does_not_cancel_started_extension_oauth_refresh() {
    let dir = tempdir().unwrap();
    let credentials = storage([(
        "extension-oauth".into(),
        serde_json::from_value(json!({
            "type":"oauth","access":"expired","refresh":"refresh","expires":0
        }))
        .unwrap(),
    )]);
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let refresh_signal = Arc::new(Mutex::new(None));
    let mut config = provider_config(
        "https://example.test/v1",
        "openai-completions",
        &["extension-model"],
    );
    config.name = Some("Extension OAuth".into());
    config.api_key = None;
    config.oauth = Some(Arc::new(TestOAuth {
        name: "Extension subscription",
        subscription: false,
        refresh_signal: Some(refresh_signal.clone()),
    }));
    runtime
        .register_provider("extension-oauth", config)
        .unwrap();
    let signal = CancellationToken::new();
    runtime
        .get_auth(
            "extension-oauth",
            AuthResolutionOverrides {
                signal: Some(&signal),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    let forwarded = refresh_signal.lock().clone().unwrap();
    signal.cancel();
    assert!(!forwarded.is_cancelled());
}

#[tokio::test]
async fn oauth_only_extension_does_not_fabricate_api_key_method() {
    let dir = tempdir().unwrap();
    let mut runtime = runtime(&environment(dir.path(), []), None, Some(Vec::new())).await;
    let config = ProviderConfigInput {
        name: Some("Extension OAuth".into()),
        api_key: None,
        oauth: Some(Arc::new(TestOAuth {
            name: "Extension subscription",
            subscription: true,
            refresh_signal: None,
        })),
        ..provider_config(
            "https://example.test/v1",
            "openai-completions",
            &["extension-model"],
        )
    };
    runtime
        .register_provider("extension-oauth", config)
        .unwrap();
    let provider = runtime.get_provider("extension-oauth").unwrap();
    assert_eq!(provider.id, "extension-oauth");
    assert_eq!(provider.name, "Extension OAuth");
    assert!(provider.auth.api_key.is_none());
    let oauth = provider.auth.oauth.as_ref().unwrap();
    assert_eq!(oauth.name(), "Extension subscription");
    assert!(oauth.is_subscription());
}

struct RegionAuth;

impl pixy_ai::auth::types::ApiKeyAuth for RegionAuth {
    fn name(&self) -> &str {
        "Region API key"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
        Box::pin(async {
            Ok(Some(pixy_ai::auth::types::AuthResult {
                auth: pixy_ai::auth::types::ModelAuth {
                    api_key: Some("test-key".into()),
                    ..Default::default()
                },
                env: None,
                session_env: Some([("AWS_REGION".to_owned(), "eu-west-1".to_owned())].into()),
                source: Some("test".into()),
            }))
        })
    }
}

#[tokio::test]
async fn one_shot_request_carries_the_session_region_from_authentication() {
    let dir = tempdir().unwrap();
    let mut runtime = runtime(&environment(dir.path(), []), None, Some(Vec::new())).await;
    let mut provider = pixy_core::core::provider_composer::ModelProvider::new(
        "regional",
        "Regional",
        pixy_ai::auth::types::ProviderAuth {
            api_key: Some(Arc::new(RegionAuth)),
            oauth: None,
        },
    );
    provider.models = vec![Arc::new(model(model_value("regional", "regional-model")))];
    runtime.register_native_provider(provider).unwrap();
    let configured = runtime.get_model("regional", "regional-model").unwrap();
    let request = runtime
        .one_shot_access("regional")
        .prepare_request(configured, SimpleStreamOptions::default(), None)
        .await
        .unwrap();
    assert_eq!(
        request
            .options
            .stream
            .session_env
            .get("AWS_REGION")
            .map(String::as_str),
        Some("eu-west-1")
    );
}

#[tokio::test]
async fn one_shot_request_rejects_a_model_from_another_provider() {
    let dir = tempdir().unwrap();
    let runtime = runtime(
        &environment(dir.path(), []),
        None,
        Some(vec![
            model(model_value("alpha", "a-model")),
            model(model_value("beta", "b-model")),
        ]),
    )
    .await;
    let foreign = runtime.get_model("beta", "b-model").unwrap();
    let error = match runtime
        .one_shot_access("alpha")
        .prepare_request(foreign, SimpleStreamOptions::default(), None)
        .await
    {
        Ok(_) => panic!("a model from another provider must be rejected"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("does not match"), "{error}");
}

mod builtin_methods {
    use pixy_ai::auth::types::{AuthType, Credential, OAuthCredential};
    use pixy_core::core::model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath};
    use tempfile::{TempDir, tempdir};

    use crate::support::{environment, storage};

    fn oauth(access: &str, refresh: &str, expires: f64) -> Credential {
        Credential::OAuth(OAuthCredential {
            access: access.to_owned(),
            refresh: refresh.to_owned(),
            expires,
            extra: serde_json::Map::new(),
        })
    }

    fn later() -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as f64
            + 60.0 * 60_000.0
    }

    async fn builtin_runtime(entries: Vec<(&str, Credential)>) -> (TempDir, ModelRuntime) {
        let dir = tempdir().unwrap();
        let runtime = ModelRuntime::create(
            &environment(dir.path(), []),
            CreateModelRuntimeOptions {
                credentials: Some(storage(
                    entries
                        .into_iter()
                        .map(|(id, credential)| (id.to_owned(), credential)),
                )),
                models_path: ModelsPath::Disabled,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        (dir, runtime)
    }

    #[derive(Debug, PartialEq)]
    struct Method {
        auth_type: AuthType,
        provider: String,
        name: String,
        method: String,
    }

    fn auth_options(runtime: &ModelRuntime, only: Option<AuthType>) -> Vec<Method> {
        runtime
            .get_providers()
            .flat_map(|provider| {
                let oauth = provider
                    .auth
                    .oauth
                    .as_ref()
                    .filter(|_| only.is_none_or(|kind| kind == AuthType::OAuth))
                    .map(|method| Method {
                        auth_type: AuthType::OAuth,
                        provider: provider.id.clone(),
                        name: provider.name.clone(),
                        method: method.name().to_owned(),
                    });
                let api_key = provider
                    .auth
                    .api_key
                    .as_ref()
                    .filter(|_| only.is_none_or(|kind| kind == AuthType::ApiKey))
                    .map(|method| Method {
                        auth_type: AuthType::ApiKey,
                        provider: provider.id.clone(),
                        name: provider.name.clone(),
                        method: method.name().to_owned(),
                    });
                oauth.into_iter().chain(api_key)
            })
            .collect()
    }

    fn has(options: &[Method], auth_type: AuthType, provider: &str, name: &str) -> bool {
        options.iter().any(|option| {
            option.auth_type == auth_type && option.provider == provider && option.name == name
        })
    }

    #[tokio::test]
    async fn projects_provider_owned_methods_names_and_status() {
        let (_dir, runtime) = builtin_runtime(Vec::new()).await;
        let options = auth_options(&runtime, None);

        assert!(
            options
                .iter()
                .any(|option| option.auth_type == AuthType::ApiKey
                    && option.provider == "amazon-bedrock"
                    && option.name == "Amazon Bedrock"
                    && option.method == "AWS credentials or bearer token")
        );
        assert!(
            options
                .iter()
                .any(|option| option.auth_type == AuthType::ApiKey
                    && option.provider == "google-vertex"
                    && option.name == "Google Vertex AI"
                    && option.method == "Google Cloud credentials")
        );
        assert!(has(&options, AuthType::OAuth, "anthropic", "Anthropic"));
        assert!(has(
            &options,
            AuthType::ApiKey,
            "cloudflare-ai-gateway",
            "Cloudflare AI Gateway"
        ));
        assert!(has(
            &options,
            AuthType::ApiKey,
            "cloudflare-workers-ai",
            "Cloudflare Workers AI"
        ));
        assert!(
            auth_options(&runtime, Some(AuthType::ApiKey))
                .iter()
                .all(|option| option.auth_type == AuthType::ApiKey)
        );
        assert!(
            auth_options(&runtime, Some(AuthType::OAuth))
                .iter()
                .all(|option| option.auth_type == AuthType::OAuth)
        );
        assert!(!options.iter().any(
            |option| option.provider == "openai-codex" && option.auth_type == AuthType::ApiKey
        ));
    }

    #[tokio::test]
    async fn attaches_the_providers_active_auth_status_to_every_method_option() {
        let (_dir, runtime) =
            builtin_runtime(vec![("anthropic", oauth("access", "refresh", later()))]).await;

        let options: Vec<Method> = auth_options(&runtime, None)
            .into_iter()
            .filter(|option| option.provider == "anthropic")
            .collect();
        assert_eq!(options.len(), 2);
        let check = runtime
            .check_auth("anthropic", Default::default())
            .await
            .unwrap()
            .expect("anthropic auth");
        assert_eq!(check.auth_type, AuthType::OAuth);
    }

    #[tokio::test]
    async fn distinguishes_subscription_oauth_from_generic_oauth_sign_in() {
        let (_dir, runtime) = builtin_runtime(vec![
            (
                "anthropic",
                oauth("anthropic-access", "anthropic-refresh", later()),
            ),
            (
                "openrouter",
                oauth("openrouter-key", "", 9_007_199_254_740_991.0),
            ),
            ("radius", oauth("radius-access", "radius-refresh", later())),
        ])
        .await;

        assert!(runtime.is_using_oauth("anthropic"));
        assert!(runtime.is_using_subscription("anthropic"));
        assert!(runtime.is_using_oauth("openrouter"));
        assert!(!runtime.is_using_subscription("openrouter"));
        assert!(runtime.is_using_oauth("radius"));
        assert!(!runtime.is_using_subscription("radius"));
    }
}
