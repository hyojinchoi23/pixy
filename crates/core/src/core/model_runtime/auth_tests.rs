use std::sync::atomic::{AtomicUsize, Ordering};

use pixy_ai::auth::credential_store::InMemoryCredentialStore;
use serde_json::json;

use super::*;

struct TestAuthContext<'a>(&'a [(&'a str, &'a str)]);

impl AuthContext for TestAuthContext<'_> {
    fn env(&self, name: &str) -> Option<String> {
        self.raw_env(name).filter(|value| !value.trim().is_empty())
    }

    fn raw_env(&self, name: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }

    fn file_exists(&self, path: &str) -> bool {
        self.env("GOOGLE_APPLICATION_CREDENTIALS").as_deref() == Some(path)
    }
}

#[tokio::test]
async fn catalog_auth_preserves_api_key_priority_sources_and_login_names() {
    let context: Arc<dyn AuthContext> = Arc::new(TestAuthContext(&[]));
    let native = builtin_providers(context.clone())
        .into_iter()
        .map(|provider| (provider.id().to_owned(), provider))
        .collect();
    let providers = builtins(None, &context, &native).unwrap();
    let stored = ApiKeyCredential {
        key: Some("test-stored-key".into()),
        env: None,
    };
    let openai_keys = &[("OPENAI_API_KEY", "test-env-key")];
    let anthropic_keys = &[
        ("ANTHROPIC_AUTH_TOKEN", "test-bearer-key"),
        ("ANTHROPIC_OAUTH_TOKEN", "test-oauth-key"),
        ("ANTHROPIC_API_KEY", "test-env-key"),
    ];
    let qwen_keys = &[
        ("QWEN_TOKEN_PLAN_TEAM_API_KEY", "test-team-key"),
        ("QWEN_TOKEN_PLAN_API_KEY", "test-shared-key"),
    ];
    let vertex_env = &[
        ("GOOGLE_APPLICATION_CREDENTIALS", "/test/vertex-adc.json"),
        ("GOOGLE_CLOUD_PROJECT", "test-project"),
        ("GOOGLE_CLOUD_LOCATION", "test-location"),
    ];
    let cases: &[(_, &[_], _, _, _, _)] = &[
        (
            "openai",
            openai_keys,
            Some(&stored),
            "OpenAI API key",
            "stored credential",
            (Some("test-stored-key"), None),
        ),
        (
            "openai",
            &[("OPENAI_API_KEY", " ")],
            None,
            "OpenAI API key",
            "OPENAI_API_KEY",
            (Some(" "), None),
        ),
        (
            "anthropic",
            anthropic_keys,
            Some(&stored),
            "Anthropic API key",
            "stored credential",
            (Some("test-stored-key"), None),
        ),
        (
            "anthropic",
            anthropic_keys,
            None,
            "Anthropic API key",
            "ANTHROPIC_AUTH_TOKEN",
            (None, Some("Bearer test-bearer-key")),
        ),
        (
            "anthropic",
            &anthropic_keys[1..],
            None,
            "Anthropic API key",
            "ANTHROPIC_OAUTH_TOKEN",
            (Some("test-oauth-key"), None),
        ),
        (
            "anthropic",
            &anthropic_keys[2..],
            None,
            "Anthropic API key",
            "ANTHROPIC_API_KEY",
            (Some("test-env-key"), None),
        ),
        (
            "qwen-token-plan",
            qwen_keys,
            None,
            "Qwen Token Plan Team API key",
            "QWEN_TOKEN_PLAN_TEAM_API_KEY",
            (Some("test-team-key"), None),
        ),
        (
            "qwen-token-plan",
            &qwen_keys[1..],
            None,
            "Qwen Token Plan Team API key",
            "QWEN_TOKEN_PLAN_API_KEY",
            (Some("test-shared-key"), None),
        ),
        (
            "qwen-token-plan-individual",
            qwen_keys,
            None,
            "Qwen Token Plan Individual API key",
            "QWEN_TOKEN_PLAN_API_KEY",
            (Some("test-shared-key"), None),
        ),
        (
            "google-vertex",
            vertex_env,
            None,
            "Google Cloud credentials",
            "gcloud application default credentials",
            (None, None),
        ),
        (
            "amazon-bedrock",
            &[("AWS_PROFILE", "test-profile")],
            None,
            "AWS credentials or bearer token",
            "AWS_PROFILE",
            (None, None),
        ),
    ];
    let signal = CancellationToken::new();
    for &(id, env, credential, name, source, (key, bearer)) in cases {
        let context = TestAuthContext(env);
        let auth = providers[id].auth.api_key.as_deref().unwrap();
        assert!(auth.has_login(), "{id}");
        assert_eq!(auth.name(), name, "{id}");
        let check = auth
            .check(&context, credential, &signal)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(check.auth_type, AuthType::ApiKey, "{id}");
        assert_eq!(check.source.as_deref(), Some(source), "{id}");
        let resolved = auth
            .resolve(&context, credential, &signal)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolved.auth.api_key.as_deref(), key, "{id}");
        assert_eq!(
            resolved
                .auth
                .headers
                .get("Authorization")
                .and_then(Option::as_deref),
            bearer,
            "{id}"
        );
    }
}

#[tokio::test]
async fn supplied_models_keep_provider_specific_and_unregistered_auth() {
    let context: Arc<dyn AuthContext> =
        Arc::new(TestAuthContext(&[("COPILOT_GITHUB_TOKEN", "test-env-key")]));
    let models = ["custom-provider", "github-copilot"].map(|provider| {
        serde_json::from_value::<ConfiguredModel>(json!({
            "id": "custom-model", "name": "Custom Model", "api": "openai-completions",
            "provider": provider, "baseUrl": "https://example.test", "input": ["text"],
            "reasoning": false, "contextWindow": 16000, "maxTokens": 8000,
            "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }
        }))
        .unwrap()
    });
    let providers = builtins(Some(models.into()), &context, &IndexMap::new()).unwrap();
    let custom = &providers["custom-provider"];
    assert_eq!(custom.name, "custom-provider");
    assert_eq!(custom.models[0].id, "custom-model");
    assert!(custom.auth.oauth.is_none());
    let api_key = custom.auth.api_key.as_deref().unwrap();
    assert!(api_key.has_login());
    assert_eq!(api_key.name(), "custom-provider API key");
    let signal = CancellationToken::new();
    assert!(
        api_key
            .check(&*context, None, &signal)
            .await
            .unwrap()
            .is_none()
    );
    let stored = ApiKeyCredential {
        key: Some("test-stored-key".into()),
        env: None,
    };
    let check = api_key
        .check(&*context, Some(&stored), &signal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(check.auth_type, AuthType::ApiKey);
    assert_eq!(check.source.as_deref(), Some("stored credential"));
    let copilot = &providers["github-copilot"].auth;
    let api_key = copilot.api_key.as_deref().unwrap();
    assert_eq!(api_key.name(), "github-copilot API key");
    let check = api_key
        .check(&*context, None, &signal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(check.auth_type, AuthType::ApiKey);
    assert_eq!(check.source.as_deref(), Some("COPILOT_GITHUB_TOKEN"));
    assert_eq!(copilot.oauth.as_deref().unwrap().name(), "GitHub Copilot");
}

#[tokio::test]
async fn provider_listing_keeps_oauth_loaders_idle() {
    let temp = tempfile::tempdir().unwrap();
    let oauth_loads = Arc::new(AtomicUsize::new(0));
    let loads = oauth_loads.clone();
    let environment = SessionEnvironment::new(temp.path(), temp.path(), move |name| {
        const EXTRA_CA_ENV: &str = "NODE_EXTRA_CA_CERTS";
        if name == EXTRA_CA_ENV {
            loads.fetch_add(1, Ordering::Relaxed);
        }
        None
    });
    let credential = OAuthCredential {
        refresh: "test-refresh".into(),
        access: "test-access".into(),
        expires: 0.0,
        extra: Default::default(),
    };
    let runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            models_path: ModelsPath::Disabled,
            credentials: Some(Arc::new(InMemoryCredentialStore::new(IndexMap::from([(
                "openai".into(),
                Credential::OAuth(credential.clone()),
            )])))),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let logins = runtime
        .get_providers()
        .filter_map(|provider| {
            let oauth = provider.auth.oauth.as_deref()?;
            Some((
                provider.id.as_str(),
                oauth.name(),
                oauth.login_label(),
                oauth.is_subscription(),
            ))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        logins,
        [
            ("anthropic", "Anthropic (Claude Pro/Max)", None, true),
            ("github-copilot", "GitHub Copilot", None, true),
            (
                "kimi-coding",
                "Kimi Code (subscription)",
                Some("Sign in with Kimi Code"),
                true
            ),
            (
                "meta",
                "Meta (Muse subscription)",
                Some("Sign in with Meta"),
                true
            ),
            (
                "openai",
                "OpenAI (ChatGPT subscription)",
                Some("Sign in with ChatGPT"),
                true
            ),
            ("openai-codex", "OpenAI (ChatGPT Plus/Pro)", None, true),
            (
                "openrouter",
                "OpenRouter OAuth",
                Some("Sign in with OpenRouter"),
                false
            ),
            (
                "xai",
                "xAI (Grok/X subscription)",
                Some("Sign in with SuperGrok or X Premium"),
                true
            ),
        ]
    );
    let check = runtime
        .check_auth("openai", Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(check.auth_type, AuthType::OAuth);
    assert_eq!(check.source.as_deref(), Some("OAuth"));
    assert_eq!(oauth_loads.load(Ordering::Relaxed), 0);
    let oauth = runtime
        .get_provider("openai")
        .unwrap()
        .auth
        .oauth
        .as_deref()
        .unwrap();
    let auth = oauth.to_auth(&credential).await.unwrap();
    assert_eq!(auth.api_key.as_deref(), Some("test-access"));
    assert_eq!(oauth_loads.load(Ordering::Relaxed), 1);
}
