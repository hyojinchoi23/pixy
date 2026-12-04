use std::fs;

use tempfile::TempDir;

use crate::management_commands::{Run, run, write_models};

fn setup(credentials: serde_json::Value) -> TempDir {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());
    fs::write(
        dir.path().join("agent").join("auth.json"),
        credentials.to_string(),
    )
    .unwrap();
    dir
}

fn stored(dir: &TempDir) -> serde_json::Value {
    let text = fs::read_to_string(dir.path().join("agent").join("auth.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn oauth() -> serde_json::Value {
    serde_json::json!({"type": "oauth", "access": "access", "refresh": "refresh", "expires": 4_102_444_800_000_i64})
}

async fn logout(dir: &TempDir, args: &[&str]) -> Run {
    let mut argv = vec!["auth", "logout"];
    argv.extend(args);
    run(dir.path(), &argv).await
}

#[tokio::test]
async fn requires_exactly_one_provider() {
    let dir = setup(serde_json::json!({}));
    for args in [&[][..], &["--api-key"][..], &["radius", "extra"][..]] {
        let result = logout(&dir, args).await;
        assert_eq!(result.code, 1);
        assert_eq!(result.stderr, "Usage: pixy auth logout <provider>\n");
    }
}

#[tokio::test]
async fn removes_a_stored_account_login() {
    let dir = setup(serde_json::json!({"openrouter": oauth()}));
    let result = logout(&dir, &["openrouter"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "Logged out of OpenRouter.\n");
    assert!(stored(&dir).get("openrouter").is_none());
}

#[tokio::test]
async fn removes_a_stored_api_key_by_provider_name_and_keeps_other_credentials() {
    let dir = setup(
        serde_json::json!({"openai": {"type": "api_key", "key": "sk-test"}, "radius": oauth()}),
    );
    let result = logout(&dir, &["OpenAI"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "Removed stored API key for OpenAI. Environment variables and models.json config are unchanged.\n"
    );
    let remaining = stored(&dir);
    assert!(remaining.get("openai").is_none());
    assert_eq!(remaining["radius"]["type"], "oauth");
}

#[tokio::test]
async fn succeeds_when_nothing_is_stored_so_it_can_be_repeated() {
    let dir = setup(serde_json::json!({}));
    let result = logout(&dir, &["openrouter"]).await;
    assert_eq!(result.code, 0);
    assert_eq!(
        result.stdout,
        "No stored credentials for OpenRouter. Environment variables and models.json config are unchanged.\n"
    );
}

#[tokio::test]
async fn removes_credentials_of_providers_that_are_not_loaded_matched_by_id() {
    let dir = setup(serde_json::json!({"extension-provider": oauth()}));
    let result = logout(&dir, &["extension-provider"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "Logged out of extension-provider.\n");
    assert!(stored(&dir).get("extension-provider").is_none());
}

#[tokio::test]
async fn rejects_an_unknown_provider_and_lists_the_stored_credentials() {
    let dir = setup(serde_json::json!({"radius": oauth()}));
    let result = logout(&dir, &["nope"]).await;
    assert_eq!(result.code, 1);
    assert_eq!(
        result.stderr,
        "Unknown provider \"nope\".\nStored credentials: radius\n"
    );
}

mod direct {
    use std::sync::{Arc, Mutex};

    use pixy_ai::auth::types::{
        AuthError, AuthErrorKind, AuthFuture, AuthOperationOptions, Credential, CredentialInfo,
        CredentialStore, CredentialUpdate, ProviderAuth,
    };
    use pixy_core::{
        cli::{
            auth_logout::{AuthLogoutOptions, run_auth_logout},
            auth_terminal::AuthOutput,
        },
        core::{
            model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
            provider_composer::ModelProvider,
            session_environment::SessionEnvironment,
        },
    };
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use crate::{credential_print::oauth, support::storage};

    #[derive(Default)]
    struct Capture {
        lines: Mutex<Vec<String>>,
        errors: Mutex<Vec<String>>,
    }

    impl AuthOutput for Capture {
        fn write(&self, line: &str) {
            self.lines.lock().unwrap().push(line.to_owned());
        }

        fn error(&self, line: &str) {
            self.errors.lock().unwrap().push(line.to_owned());
        }
    }

    struct FailingDelete(Arc<dyn CredentialStore>);

    impl CredentialStore for FailingDelete {
        fn read<'a>(
            &'a self,
            provider_id: &'a str,
            options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            self.0.read(provider_id, options)
        }

        fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
            self.0.list(options)
        }

        fn modify<'a>(
            &'a self,
            provider_id: &'a str,
            update: CredentialUpdate,
            options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            self.0.modify(provider_id, update, options)
        }

        fn delete<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Io, "storage failed")) })
        }
    }

    async fn runtime(dir: &TempDir, credentials: Arc<dyn CredentialStore>) -> ModelRuntime {
        ModelRuntime::create(
            &SessionEnvironment::new(dir.path(), dir.path(), |_| None),
            CreateModelRuntimeOptions {
                credentials: Some(credentials),
                models_path: ModelsPath::Disabled,
                allow_model_network: false,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    async fn run(runtime: ModelRuntime, args: &[&str]) -> (i32, Capture) {
        let runtime = parking_lot::Mutex::new(runtime);
        let capture = Capture::default();
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let code = run_auth_logout(
            &args,
            AuthLogoutOptions {
                runtime: &runtime,
                terminal: &capture,
                app_name: "pi",
                signal: CancellationToken::new(),
            },
        )
        .await;
        (code, capture)
    }

    fn radius_oauth() -> Credential {
        oauth("access", 4_102_444_800_000.0)
    }

    #[tokio::test]
    async fn reports_credential_removal_failures() {
        let dir = TempDir::new().unwrap();
        let store = storage([("radius".to_owned(), radius_oauth())]);
        let runtime = runtime(&dir, Arc::new(FailingDelete(store))).await;

        let (code, capture) = run(runtime, &["radius"]).await;

        assert_eq!(code, 1);
        assert_eq!(
            capture.errors.lock().unwrap().clone(),
            ["Logout failed: storage failed"]
        );
    }

    #[tokio::test]
    async fn reports_committed_credential_removal_separately_from_a_failed_logout() {
        let dir = TempDir::new().unwrap();
        let mut runtime = runtime(&dir, storage([("radius".to_owned(), radius_oauth())])).await;
        let provider = ModelProvider::new("radius", "Radius", ProviderAuth::default())
            .with_refresh_models(Arc::new(|context| {
                Box::pin(async move {
                    if context.allow_network {
                        return Ok(());
                    }
                    Err(AuthError::new(AuthErrorKind::Auth, "snapshot failed"))
                })
            }));
        runtime.register_native_provider(provider).unwrap();

        let (code, capture) = run(runtime, &["radius"]).await;

        assert_eq!(code, 1);
        let errors = capture.errors.lock().unwrap().clone();
        assert!(
            errors[0].contains(
                "Credentials removed for Radius, but local model state could not be synchronized:"
            ),
            "{errors:?}"
        );
    }
}
