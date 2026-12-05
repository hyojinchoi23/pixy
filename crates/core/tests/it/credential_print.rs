use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use pixy_ai::auth::types::{
    ApiKeyCredential, AuthFuture, AuthInteraction, AuthOperationOptions, Credential,
    CredentialStore, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential, ProviderAuth,
};
use pixy_core::{
    cli::{
        args::parse_args,
        auth_command::{AuthCommand, AuthCommandKind, is_auth_command_help, parse_auth_command},
        credential_print::resolve_credential_for_print,
    },
    core::{
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        provider_composer::ModelProvider,
        session_environment::SessionEnvironment,
    },
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::{
    management_commands::{run, write_models},
    support::storage,
};

pub(crate) fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub(crate) fn api_key(key: &str) -> Credential {
    Credential::ApiKey(ApiKeyCredential {
        key: Some(key.to_owned()),
        env: None,
    })
}

pub(crate) fn oauth(access: &str, expires: f64) -> Credential {
    Credential::OAuth(OAuthCredential {
        refresh: "test-refresh-token".to_owned(),
        access: access.to_owned(),
        expires,
        extra: serde_json::Map::new(),
    })
}

pub(crate) fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64
}

pub(crate) struct Fixture {
    pub(crate) _dir: TempDir,
    pub(crate) credentials: Arc<dyn CredentialStore>,
    pub(crate) runtime: ModelRuntime,
}

pub(crate) async fn create_runtime(
    entries: Vec<(&str, Credential)>,
    skip_initial_refresh: bool,
) -> Fixture {
    create_runtime_with_env(entries, skip_initial_refresh, &[]).await
}

async fn create_runtime_with_env(
    entries: Vec<(&str, Credential)>,
    skip_initial_refresh: bool,
    env: &[(&str, &str)],
) -> Fixture {
    let dir = TempDir::new().unwrap();
    let credentials = storage(
        entries
            .into_iter()
            .map(|(id, credential)| (id.to_owned(), credential)),
    );
    let runtime = ModelRuntime::create(
        &SessionEnvironment::new(dir.path(), dir.path(), |_| None).with_env_overrides(env),
        CreateModelRuntimeOptions {
            credentials: Some(credentials.clone()),
            models_path: ModelsPath::Disabled,
            allow_model_network: false,
            skip_initial_refresh,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Fixture {
        _dir: dir,
        credentials,
        runtime,
    }
}

pub(crate) struct CountingOAuth {
    pub(crate) refreshed: Arc<AtomicUsize>,
    pub(crate) fresh_access: &'static str,
}

impl OAuthAuth for CountingOAuth {
    fn name(&self) -> &str {
        "ChatGPT Plus/Pro (Codex Subscription)"
    }

    fn login<'a>(
        &'a self,
        _interaction: &'a dyn AuthInteraction,
        _options: LoginOptions<'a>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async {
            Err(pixy_ai::auth::types::AuthError::new(
                pixy_ai::auth::types::AuthErrorKind::OAuth,
                "unused",
            ))
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            self.refreshed.fetch_add(1, Ordering::SeqCst);
            Ok(OAuthCredential {
                access: self.fresh_access.to_owned(),
                expires: now_ms() + 60.0 * 60.0 * 1000.0,
                ..credential.clone()
            })
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(credential.access.clone()),
                ..Default::default()
            })
        })
    }
}

pub(crate) fn replace_codex_refresh(
    runtime: &mut ModelRuntime,
    fresh_access: &'static str,
) -> Arc<AtomicUsize> {
    let refreshed = Arc::new(AtomicUsize::new(0));
    runtime
        .register_native_provider(ModelProvider::new(
            "openai-codex",
            "OpenAI Codex",
            ProviderAuth {
                api_key: None,
                oauth: Some(Arc::new(CountingOAuth {
                    refreshed: refreshed.clone(),
                    fresh_access,
                })),
            },
        ))
        .unwrap();
    refreshed
}

#[tokio::test]
async fn prints_a_resolved_api_key() {
    let fixture = create_runtime(vec![("openai", api_key("test-api-key"))], false).await;
    let parsed = parse_args(&args(&["--provider", "openai"]));

    assert_eq!(
        resolve_credential_for_print(&parsed, &fixture.runtime, AuthCommandKind::ApiKey, None)
            .await
            .unwrap(),
        "test-api-key"
    );
}

#[tokio::test]
async fn resolves_model_without_provider_only_among_catalog_models_of_configured_providers() {
    let fixture = create_runtime(
        vec![
            ("openai", api_key("openai-test-key")),
            ("anthropic", api_key("anthropic-test-key")),
        ],
        false,
    )
    .await;

    assert_eq!(
        resolve_credential_for_print(
            &parse_args(&args(&["--model", "gpt-5.5"])),
            &fixture.runtime,
            AuthCommandKind::ApiKey,
            None,
        )
        .await
        .unwrap(),
        "openai-test-key"
    );
}

#[tokio::test]
async fn resolves_model_without_provider_for_a_key_from_an_environment_variable() {
    let fixture =
        create_runtime_with_env(vec![], false, &[("OPENAI_API_KEY", "test-env-key")]).await;
    let parsed = parse_args(&args(&["--model", "gpt-5.5"]));

    assert_eq!(
        resolve_credential_for_print(&parsed, &fixture.runtime, AuthCommandKind::ApiKey, None)
            .await
            .unwrap(),
        "test-env-key"
    );
}

#[tokio::test]
async fn prints_a_models_json_key_without_an_explicit_provider() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());

    let result = run(dir.path(), &["auth", "print-api-key", "--model", "mock-1"]).await;

    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "test-key\n");
}

#[tokio::test]
async fn reports_model_not_found_when_no_auth_is_configured() {
    let dir = TempDir::new().unwrap();
    let result = run(dir.path(), &["auth", "print-api-key", "--model", "gpt-5.5"]).await;

    assert_eq!(result.code, 1);
    assert!(result.stdout.is_empty());
    assert!(result.stderr.contains("Model \"gpt-5.5\" not found"));
}

#[tokio::test]
async fn reports_ambiguous_models_in_provider_order() {
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    let provider = |key| {
        serde_json::json!({
            "baseUrl": "https://example.test/v1",
            "api": "openai-completions",
            "apiKey": key,
            "models": [{"id": "shared-model", "name": "Shared model"}]
        })
    };
    let models = serde_json::json!({"providers": {
        "first": provider("test-first-key"),
        "second": provider("test-second-key")
    }});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();

    let result = run(
        dir.path(),
        &["auth", "print-api-key", "--model", "shared-model"],
    )
    .await;

    assert_eq!(result.code, 1);
    assert!(result.stdout.is_empty());
    assert!(
        result
            .stderr
            .contains("Multiple configured providers matched (first, second). Specify --provider."),
        "{}",
        result.stderr
    );
}

#[tokio::test]
async fn does_not_print_an_environment_api_key_as_a_bearer_token() {
    let fixture =
        create_runtime_with_env(vec![], false, &[("OPENAI_API_KEY", "test-env-key")]).await;
    let parsed = parse_args(&args(&["--model", "gpt-5.5"]));

    assert_eq!(
        resolve_credential_for_print(
            &parsed,
            &fixture.runtime,
            AuthCommandKind::BearerToken,
            None
        )
        .await
        .unwrap_err()
        .0,
        "No usable OAuth bearer token is configured"
    );
}

#[tokio::test]
async fn prints_bearer_tokens_resolved_from_an_authorization_header() {
    let fixture = create_runtime(
        vec![(
            "kimi-coding",
            oauth("header-test-token", now_ms() + 60.0 * 60.0 * 1000.0),
        )],
        false,
    )
    .await;
    let parsed = parse_args(&args(&["--provider", "kimi-coding"]));

    assert_eq!(
        resolve_credential_for_print(
            &parsed,
            &fixture.runtime,
            AuthCommandKind::BearerToken,
            None
        )
        .await
        .unwrap(),
        "header-test-token"
    );
}

#[tokio::test]
async fn refreshes_an_expired_oauth_token_before_printing_it() {
    let mut fixture =
        create_runtime(vec![("openai-codex", oauth("old-test-token", 0.0))], false).await;
    let refreshed = replace_codex_refresh(&mut fixture.runtime, "fresh-test-token");
    let parsed = parse_args(&args(&["--provider", "openai-codex"]));

    assert_eq!(
        resolve_credential_for_print(
            &parsed,
            &fixture.runtime,
            AuthCommandKind::BearerToken,
            None
        )
        .await
        .unwrap(),
        "fresh-test-token"
    );
    assert_eq!(refreshed.load(Ordering::SeqCst), 1);
    let stored = fixture
        .credentials
        .read("openai-codex", AuthOperationOptions::default())
        .await
        .unwrap();
    let Some(Credential::OAuth(stored)) = stored else {
        panic!("expected a stored OAuth credential");
    };
    assert_eq!(stored.access, "fresh-test-token");
}

#[tokio::test]
async fn reports_unknown_auth_options_like_package_commands() {
    let dir = TempDir::new().unwrap();
    let result = run(
        dir.path(),
        &[
            "auth",
            "check",
            "--provider",
            "openai-codex",
            "--credentails",
        ],
    )
    .await;
    assert!(
        result
            .stderr
            .contains("Unknown option --credentails for \"auth check\"."),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains(
            "Use \"pixy --help\" or \"pixy auth check --provider <provider> [--json] [--credentials] [--no-refresh]\"."
        ),
        "{}",
        result.stderr
    );
    assert_eq!(result.code, 1);
}

#[tokio::test]
async fn parses_credential_commands_and_rejects_invalid_arguments_or_credential_types() {
    let fixture = create_runtime(
        vec![(
            "openai-codex",
            oauth(
                "test-token-not-to-be-printed",
                now_ms() + 60.0 * 60.0 * 1000.0,
            ),
        )],
        false,
    )
    .await;

    assert_eq!(
        parse_auth_command(
            &args(&["auth", "print-api-key", "--provider", "openai"]),
            "pi"
        ),
        Ok(Some(AuthCommand {
            kind: AuthCommandKind::ApiKey,
            args: args(&["--provider", "openai"]),
            json: false,
            credentials: false,
            no_refresh: false,
            min_expiry_ms: None,
        }))
    );
    assert_eq!(
        parse_auth_command(&args(&["auth", "print-bearer-token"]), "pi")
            .unwrap()
            .map(|command| command.kind),
        Some(AuthCommandKind::BearerToken)
    );
    assert_eq!(
        parse_auth_command(
            &args(&["auth", "print-bearer-token", "--min-expiry", "30m"]),
            "pi"
        ),
        Ok(Some(AuthCommand {
            kind: AuthCommandKind::BearerToken,
            args: Vec::new(),
            json: false,
            credentials: false,
            no_refresh: false,
            min_expiry_ms: Some(30 * 60_000),
        }))
    );
    assert!(
        parse_auth_command(
            &args(&["auth", "print-api-key", "--min-expiry", "30m"]),
            "pi"
        )
        .unwrap_err()
        .0
        .contains("only supported by print-bearer-token")
    );
    assert!(is_auth_command_help(&args(&["auth", "--help"])));
    assert!(is_auth_command_help(&args(&[
        "auth",
        "print-api-key",
        "--help"
    ])));
    assert!(is_auth_command_help(&args(&[
        "auth",
        "print-bearer-token",
        "-h"
    ])));
    assert!(is_auth_command_help(&args(&["auth", "check", "--help"])));
    assert!(parse_auth_command(&args(&["auth", "unknown"]), "pi").is_err());
    assert!(
        resolve_credential_for_print(
            &parse_args(&Vec::<String>::new()),
            &fixture.runtime,
            AuthCommandKind::ApiKey,
            None
        )
        .await
        .unwrap_err()
        .0
        .contains("requires --provider <provider> or --model <model>")
    );
    assert!(
        resolve_credential_for_print(
            &parse_args(&args(&["--provider", "openai-codex"])),
            &fixture.runtime,
            AuthCommandKind::ApiKey,
            None,
        )
        .await
        .unwrap_err()
        .0
        .contains("configured with OAuth")
    );
}
