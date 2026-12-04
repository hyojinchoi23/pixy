use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use pixy_core::{
    cli::{
        auth_login::{AuthLoginOptions, run_auth_login},
        auth_terminal::{AuthOutput, LoginTerminal},
    },
    core::{
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        session_environment::SessionEnvironment,
    },
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::fake_http::{Response, Server};

static ONE_LOGIN_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Default)]
struct Scripted {
    interactive: bool,
    answers: Mutex<VecDeque<String>>,
    lines: Mutex<Vec<String>>,
    errors: Mutex<Vec<String>>,
    opened: Mutex<Vec<String>>,
    prompts: Mutex<Vec<String>>,
}

impl Scripted {
    fn new(answers: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            interactive: true,
            answers: Mutex::new(answers.iter().map(|answer| (*answer).to_owned()).collect()),
            ..Default::default()
        })
    }

    fn next(&self, message: &str) -> Result<String, String> {
        self.prompts.lock().unwrap().push(message.to_owned());
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| "Login cancelled".to_owned())
    }
}

impl AuthOutput for Scripted {
    fn write(&self, line: &str) {
        self.lines.lock().unwrap().push(line.to_owned());
    }

    fn error(&self, line: &str) {
        self.errors.lock().unwrap().push(line.to_owned());
    }
}

impl LoginTerminal for Scripted {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn question<'a>(
        &'a self,
        message: &'a str,
        _signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { self.next(message) })
    }

    fn secret<'a>(
        &'a self,
        message: &'a str,
        _signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { self.next(message) })
    }

    fn open_url(&self, url: &str) {
        self.opened.lock().unwrap().push(url.to_owned());
    }
}

fn environment(root: &Path) -> SessionEnvironment {
    let agent = root.join("agent");
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    SessionEnvironment::new(&project, root, move |name| {
        (name == "PIXY_CODING_AGENT_DIR").then(|| agent.to_string_lossy().into_owned())
    })
}

async fn runtime(root: &Path) -> parking_lot::Mutex<ModelRuntime> {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    ModelRuntime::create(
        &environment(root),
        CreateModelRuntimeOptions {
            auth_path: Some(agent.join("auth.json")),
            models_path: ModelsPath::File(agent.join("models.json")),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .map(parking_lot::Mutex::new)
    .unwrap()
}

async fn login(
    root: &Path,
    runtime: &parking_lot::Mutex<ModelRuntime>,
    terminal: Arc<Scripted>,
    args: &[&str],
    offline: bool,
) -> i32 {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let _only = ONE_LOGIN_AT_A_TIME.lock().await;
    run_auth_login(
        &args,
        AuthLoginOptions {
            runtime,
            terminal,
            app_name: "pixy".into(),
            config_dir_name: ".pixy".into(),
            agent_dir: root.join("agent"),
            cwd: root.join("project"),
            device_id: Arc::new(|| "device-1".into()),
            signal: CancellationToken::new(),
            offline,
        },
    )
    .await
}

pub(crate) fn gateway() -> Server {
    let polls = Arc::new(Mutex::new(0));
    Server::start(
        move |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v1/oauth/device") => Response::json(
                200,
                serde_json::json!({
                    "device_code": "dev-123",
                    "user_code": "ABCD-1234",
                    "verification_uri": "https://example.com/verify",
                    "expires_in": 60,
                    "interval": 1,
                }),
            ),
            ("POST", "/v1/oauth/token") => {
                let mut count = polls.lock().unwrap();
                *count += 1;
                if *count == 1 {
                    Response::json(400, serde_json::json!({"error": "authorization_pending"}))
                } else {
                    Response::json(
                        200,
                        serde_json::json!({
                            "access_token": "radius-access",
                            "refresh_token": "radius-refresh",
                            "expires_in": 3600,
                            "scope": "gateway offline_access",
                        }),
                    )
                }
            }
            ("GET", "/v1/config") => Response::json(
                200,
                serde_json::json!({
                    "baseUrl": "https://gateway.invalid/v1",
                    "models": [{
                        "id": "gw-model",
                        "name": "Gateway Model",
                        "reasoning": true,
                        "input": ["text"],
                        "contextWindow": 1000,
                        "maxTokens": 100,
                        "cost": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0},
                    }],
                }),
            ),
            _ => Response::json(404, serde_json::json!({})),
        },
    )
}

pub(crate) fn write_radius_models(root: &Path, server: &Server) {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    let models = serde_json::json!({"providers": {"radius": {
        "name": "Radius",
        "baseUrl": format!("{}/v1", server.url()),
        "oauth": "radius",
    }}});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
}

#[tokio::test]
async fn signs_in_with_a_device_code_against_a_fake_gateway_and_configures_radius_mcp() {
    let dir = TempDir::new().unwrap();
    let server = gateway();
    write_radius_models(dir.path(), &server);
    let runtime = runtime(dir.path()).await;
    let terminal = Scripted::new(&[]);

    let code = login(
        dir.path(),
        &runtime,
        terminal.clone(),
        &["radius", "--no-browser"],
        false,
    )
    .await;

    let lines = terminal.lines.lock().unwrap().clone();
    let errors = terminal.errors.lock().unwrap().clone();
    assert_eq!(
        code,
        0,
        "{lines:?} {errors:?} {:?}",
        terminal.prompts.lock().unwrap()
    );
    assert!(
        lines.iter().any(|line| line.contains("ABCD-1234")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line == "Waiting for authentication...")
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("Logged in to Radius. Credentials saved to")),
        "{lines:?}"
    );
    assert!(terminal.opened.lock().unwrap().is_empty());
    let auth: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("agent/auth.json")).unwrap())
            .unwrap();
    assert_eq!(auth["radius"]["type"], "oauth");
    assert_eq!(auth["radius"]["access"], "radius-access");
    let mcp: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("agent/mcp.json")).unwrap())
            .unwrap();
    assert_eq!(mcp["mcpServers"]["radius"]["auth"]["provider"], "radius");
    assert_eq!(
        mcp["mcpServers"]["radius"]["url"],
        format!("{}/mcp", server.url())
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("Added MCP server \"radius\"")),
        "{lines:?}"
    );
    let store = fs::read_to_string(dir.path().join("agent/models-store.json")).unwrap();
    assert!(store.contains("gw-model"), "{store}");
    assert!(server.seen().contains(&"GET /v1/config".to_owned()));
}

#[tokio::test]
async fn saves_an_api_key_typed_at_the_secret_prompt() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(dir.path()).await;
    let terminal = Scripted::new(&["sk-fake-key"]);

    let code = login(
        dir.path(),
        &runtime,
        terminal.clone(),
        &["openai", "--api-key"],
        true,
    )
    .await;

    let lines = terminal.lines.lock().unwrap().clone();
    assert_eq!(code, 0, "{:?}", terminal.errors.lock().unwrap());
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("Saved API key for OpenAI. Credentials saved to")),
        "{lines:?}"
    );
    assert!(terminal.prompts.lock().unwrap()[0].starts_with("Enter OpenAI API key"));
    let auth: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("agent/auth.json")).unwrap())
            .unwrap();
    assert_eq!(auth["openai"]["key"], "sk-fake-key");
}

#[tokio::test]
async fn rejects_bad_requests_without_signing_in() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(dir.path()).await;
    for (args, expected) in [
        (
            &[][..],
            "Usage: pixy auth login <provider> [--api-key] [--no-browser]",
        ),
        (&["openai", "extra"][..], "Usage: pixy auth login"),
        (&["--bogus"][..], "Usage: pixy auth login"),
        (
            &["openai", "--api-key", "--no-browser"][..],
            "--no-browser only applies",
        ),
        (&["nope"][..], "Unknown provider \"nope\"."),
    ] {
        let terminal = Scripted::new(&[]);
        let code = login(dir.path(), &runtime, terminal.clone(), args, true).await;
        assert_eq!(code, 1, "{args:?}");
        let errors = terminal.errors.lock().unwrap().clone();
        assert!(errors[0].contains(expected), "{args:?}: {errors:?}");
    }
    let quiet = Arc::new(Scripted::default());
    let code = login(dir.path(), &runtime, quiet.clone(), &["openai"], true).await;
    assert_eq!(code, 1);
    assert!(quiet.errors.lock().unwrap()[0].contains("requires an interactive terminal"));
}

#[tokio::test]
async fn reports_a_cancelled_login() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(dir.path()).await;
    let terminal = Scripted::new(&[]);
    let code = login(
        dir.path(),
        &runtime,
        terminal.clone(),
        &["openai", "--api-key"],
        true,
    )
    .await;
    assert_eq!(code, 1);
    assert_eq!(
        terminal.errors.lock().unwrap().clone(),
        ["Login cancelled."]
    );
    let stored = fs::read_to_string(dir.path().join("agent/auth.json")).unwrap_or_default();
    assert!(!stored.contains("openai"), "{stored}");
}

#[cfg(unix)]
struct Blocking(Arc<Scripted>);

#[cfg(unix)]
impl AuthOutput for Blocking {
    fn write(&self, line: &str) {
        self.0.write(line);
    }

    fn error(&self, line: &str) {
        self.0.error(line);
    }
}

#[cfg(unix)]
impl LoginTerminal for Blocking {
    fn interactive(&self) -> bool {
        true
    }

    fn question<'a>(
        &'a self,
        _message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            signal.cancelled().await;
            Err("Login cancelled".to_owned())
        })
    }

    fn secret<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        self.question(message, signal)
    }

    fn open_url(&self, _url: &str) {}
}

#[cfg(unix)]
#[tokio::test]
async fn cancels_the_login_on_sigint() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(dir.path()).await;
    let inner = Scripted::new(&[]);
    let terminal: Arc<dyn LoginTerminal> = Arc::new(Blocking(inner.clone()));
    let args = vec!["openai".to_owned(), "--api-key".to_owned()];
    let signal = CancellationToken::new();
    let _only = ONE_LOGIN_AT_A_TIME.lock().await;
    let run = run_auth_login(
        &args,
        AuthLoginOptions {
            runtime: &runtime,
            terminal,
            app_name: "pixy".into(),
            config_dir_name: ".pixy".into(),
            agent_dir: dir.path().join("agent"),
            cwd: dir.path().join("project"),
            device_id: Arc::new(|| "device-1".into()),
            signal: signal.clone(),
            offline: true,
        },
    );
    let interrupter = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let status = std::process::Command::new("kill")
            .args(["-INT", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    };
    let (code, ()) = tokio::join!(run, interrupter);
    assert_eq!(code, 1);
    assert!(signal.is_cancelled());
    assert_eq!(inner.errors.lock().unwrap().clone(), ["Login cancelled."]);
}

struct Gated {
    inner: Arc<Scripted>,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl AuthOutput for Gated {
    fn write(&self, line: &str) {
        self.inner.write(line);
    }

    fn error(&self, line: &str) {
        self.inner.error(line);
    }
}

impl LoginTerminal for Gated {
    fn interactive(&self) -> bool {
        true
    }

    fn question<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        self.secret(message, signal)
    }

    fn secret<'a>(
        &'a self,
        _message: &'a str,
        _signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            Ok("sk-gated".to_owned())
        })
    }

    fn open_url(&self, _url: &str) {}
}

struct Fixed(&'static str);

impl pixy_ai::auth::types::AuthInteraction for Fixed {
    fn prompt(
        &self,
        _prompt: pixy_ai::auth::types::AuthPrompt,
        _signal: CancellationToken,
    ) -> pixy_ai::auth::types::AuthFuture<'_, String> {
        Box::pin(async move { Ok(self.0.to_owned()) })
    }

    fn notify(&self, _event: pixy_ai::auth::types::AuthEvent) {}
}

fn gated_options<'a>(
    root: &Path,
    runtime: &'a parking_lot::Mutex<ModelRuntime>,
    terminal: Arc<dyn LoginTerminal>,
) -> AuthLoginOptions<'a> {
    AuthLoginOptions {
        runtime,
        terminal,
        app_name: "pixy".into(),
        config_dir_name: ".pixy".into(),
        agent_dir: root.join("agent"),
        cwd: root.join("project"),
        device_id: Arc::new(|| "device-1".into()),
        signal: CancellationToken::new(),
        offline: true,
    }
}

#[tokio::test]
async fn a_login_through_the_cli_does_not_block_another_providers_login() {
    use pixy_core::core::model_runtime::login_shared;

    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let dir = TempDir::new().unwrap();
        let runtime = runtime(dir.path()).await;
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let terminal: Arc<dyn LoginTerminal> = Arc::new(Gated {
            inner: Scripted::new(&[]),
            started: started.clone(),
            release: release.clone(),
        });
        let args = vec!["openai".to_owned(), "--api-key".to_owned()];
        let _only = ONE_LOGIN_AT_A_TIME.lock().await;
        let cli = run_auth_login(&args, gated_options(dir.path(), &runtime, terminal));
        let other = async {
            started.notified().await;
            login_shared(
                &runtime,
                "anthropic",
                pixy_ai::auth::types::AuthType::ApiKey,
                &Fixed("sk-other"),
                Default::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            release.notify_one();
        };
        let (code, ()) = tokio::join!(cli, other);
        assert_eq!(code, 0);
        let stored = fs::read_to_string(dir.path().join("agent/auth.json")).unwrap();
        assert!(
            stored.contains("openai") && stored.contains("anthropic"),
            "{stored}"
        );
    })
    .await
    .expect("no deadlock");
}

#[tokio::test]
async fn a_logout_during_a_cli_login_applies_after_it() {
    use pixy_core::core::model_runtime::logout_shared;

    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let dir = TempDir::new().unwrap();
        let runtime = runtime(dir.path()).await;
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let terminal: Arc<dyn LoginTerminal> = Arc::new(Gated {
            inner: Scripted::new(&[]),
            started: started.clone(),
            release: release.clone(),
        });
        let args = vec!["openai".to_owned(), "--api-key".to_owned()];
        let _only = ONE_LOGIN_AT_A_TIME.lock().await;
        let cli = run_auth_login(&args, gated_options(dir.path(), &runtime, terminal));
        let logout = async {
            started.notified().await;
            let token = CancellationToken::new();
            let mut pending = Box::pin(logout_shared(&runtime, "openai", &token));
            tokio::select! {
                _ = &mut pending => panic!("logout must wait for the running login"),
                () = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
            }
            release.notify_one();
            pending.await.unwrap();
        };
        let (code, ()) = tokio::join!(cli, logout);
        assert_eq!(code, 0);
        let stored = fs::read_to_string(dir.path().join("agent/auth.json")).unwrap_or_default();
        assert!(!stored.contains("sk-gated"), "{stored}");
    })
    .await
    .expect("no deadlock");
}

struct SecretKey;

impl pixy_ai::auth::types::ApiKeyAuth for SecretKey {
    fn name(&self) -> &str {
        "Secret key"
    }

    fn has_login(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
        _signal: &'a CancellationToken,
    ) -> pixy_ai::auth::types::AuthFuture<'a, pixy_ai::auth::types::ApiKeyCredential> {
        Box::pin(async {
            Ok(pixy_ai::auth::types::ApiKeyCredential {
                key: Some("sk-secret-value".into()),
                env: None,
            })
        })
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
        _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> pixy_ai::auth::types::AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
        Box::pin(async { Ok(None) })
    }
}

#[tokio::test]
async fn reports_a_committed_login_whose_local_synchronization_failed_without_the_key() {
    let dir = TempDir::new().unwrap();
    let runtime = runtime(dir.path()).await;
    let mut provider = pixy_core::core::provider_composer::ModelProvider::new(
        "sync-fail",
        "Sync Fail",
        pixy_ai::auth::types::ProviderAuth {
            api_key: Some(Arc::new(SecretKey)),
            oauth: None,
        },
    )
    .with_refresh_models(Arc::new(|context| {
        Box::pin(async move {
            if context.allow_network {
                return Ok(());
            }
            Err(pixy_ai::auth::types::AuthError::new(
                pixy_ai::auth::types::AuthErrorKind::Auth,
                "rejected key sk-secret-value",
            ))
        })
    }));
    provider.models = Vec::new();
    runtime.lock().register_native_provider(provider).unwrap();
    let terminal = Scripted::new(&[]);

    let code = login(
        dir.path(),
        &runtime,
        terminal.clone(),
        &["sync-fail", "--api-key"],
        true,
    )
    .await;

    assert_eq!(code, 1);
    assert_eq!(
        terminal.errors.lock().unwrap().clone(),
        [
            "Logged in to Sync Fail, but local model state could not be synchronized: Credential login committed for sync-fail, but local synchronization failed"
        ]
    );
    let stored = fs::read_to_string(dir.path().join("agent/auth.json")).unwrap();
    assert!(stored.contains("sk-secret-value"), "{stored}");
}

#[cfg(unix)]
struct QuietSink;

#[cfg(unix)]
impl pixy_core::core::output_guard::OutputSink for QuietSink {
    fn write_stdout(&self, _text: &str) -> std::io::Result<()> {
        Ok(())
    }

    fn write_stderr(&self, _text: &str) -> std::io::Result<()> {
        Ok(())
    }

    fn flush_stdout(&self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn answers_two_prompts_from_one_piped_stdin_chunk() {
    use std::{io::Write, os::fd::OwnedFd, os::unix::net::UnixStream};

    use pixy_core::{
        cli::auth_terminal::ProcessLoginTerminal, core::output_guard::OutputGuard,
        main::console::Console, utils::terminal_input::TerminalInput,
    };

    let dir = TempDir::new().unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let console = Console::new(OutputGuard::new(Arc::new(QuietSink)), &environment);
    let (near, mut far) = UnixStream::pair().unwrap();
    far.write_all(b"first answer\nsecond answer\n").unwrap();
    let terminal = ProcessLoginTerminal::new(console, false, CancellationToken::new(), Vec::new())
        .with_input(TerminalInput::from_fd(OwnedFd::from(near)).unwrap());
    let signal = CancellationToken::new();

    assert_eq!(
        terminal.question("one: ", &signal).await.unwrap(),
        "first answer"
    );
    assert_eq!(
        terminal.question("two: ", &signal).await.unwrap(),
        "second answer"
    );
}

mod scripted_providers {
    use std::{
        collections::VecDeque,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    use futures::future::BoxFuture;
    use pixy_ai::auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthEvent, AuthFuture, AuthInteraction,
        AuthOperationOptions, AuthPrompt, AuthPromptOption, AuthResult, Credential,
        CredentialStore, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential, ProviderAuth,
    };
    use pixy_core::{
        cli::{
            auth_login::{AuthLoginOptions, run_auth_login},
            auth_terminal::{AuthOutput, LoginTerminal},
        },
        core::{
            model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
            provider_composer::ModelProvider,
        },
    };
    use pixy_identity::{APP_EXECUTABLE, CLI_AUTH_COMMAND};
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::{ONE_LOGIN_AT_A_TIME, environment};
    use crate::support::{model, model_value, storage};

    const PROVIDER_ID: &str = "login-test";

    #[derive(Default)]
    pub struct Script {
        interactive: bool,
        block_questions: bool,
        arm_after_save: Option<Arc<std::sync::atomic::AtomicBool>>,
        answers: Mutex<VecDeque<String>>,
        pub lines: Mutex<Vec<String>>,
        pub errors: Mutex<Vec<String>>,
        pub questions: Mutex<Vec<String>>,
        pub opened: Mutex<Vec<String>>,
    }

    impl Script {
        fn with(answers: &[&str], interactive: bool) -> Arc<Self> {
            Arc::new(Self {
                interactive,
                answers: Mutex::new(answers.iter().map(|answer| (*answer).to_owned()).collect()),
                ..Default::default()
            })
        }

        fn new(answers: &[&str]) -> Arc<Self> {
            Self::with(answers, true)
        }

        fn lines(&self) -> Vec<String> {
            self.lines.lock().unwrap().clone()
        }

        fn errors(&self) -> Vec<String> {
            self.errors.lock().unwrap().clone()
        }

        fn questions(&self) -> Vec<String> {
            self.questions.lock().unwrap().clone()
        }

        fn opened(&self) -> Vec<String> {
            self.opened.lock().unwrap().clone()
        }

        async fn answer(
            &self,
            message: &str,
            signal: &CancellationToken,
        ) -> Result<String, String> {
            self.questions.lock().unwrap().push(message.to_owned());
            if self.block_questions {
                signal.cancelled().await;
                return Err("The operation was aborted".to_owned());
            }
            if signal.is_cancelled() {
                return Err("Login cancelled".to_owned());
            }
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| format!("Unexpected prompt: {message}"))
        }
    }

    impl AuthOutput for Script {
        fn write(&self, line: &str) {
            if let Some(armed) = &self.arm_after_save
                && line.starts_with("Saved API key for")
            {
                armed.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.lines.lock().unwrap().push(line.to_owned());
        }

        fn error(&self, line: &str) {
            self.errors.lock().unwrap().push(line.to_owned());
        }
    }

    impl LoginTerminal for Script {
        fn interactive(&self) -> bool {
            self.interactive
        }

        fn question<'a>(
            &'a self,
            message: &'a str,
            signal: &'a CancellationToken,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(self.answer(message, signal))
        }

        fn secret<'a>(
            &'a self,
            message: &'a str,
            signal: &'a CancellationToken,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(self.answer(message, signal))
        }

        fn open_url(&self, url: &str) {
            self.opened.lock().unwrap().push(url.to_owned());
        }
    }

    #[derive(Clone, Copy)]
    enum AccountLogin {
        BrowserOrDevice,
        ThreeMethods,
        NoChoice,
        ThreeMethodsReturnChoice,
        BrowserOnly,
        CallbackWins,
    }

    fn option(id: &str, label: &str, description: Option<&str>) -> AuthPromptOption {
        AuthPromptOption {
            id: id.to_owned(),
            label: label.to_owned(),
            description: description.map(str::to_owned),
        }
    }

    fn select(message: &str, options: Vec<AuthPromptOption>) -> AuthPrompt {
        AuthPrompt::Select {
            message: message.to_owned(),
            options,
        }
    }

    fn three_methods() -> AuthPrompt {
        select(
            "Sign in to Login Test:",
            vec![
                option("browser", "Browser", None),
                option("device", "Device code", None),
                option("copy", "Copy code", None),
            ],
        )
    }

    fn manual_code(placeholder: &str) -> AuthPrompt {
        AuthPrompt::ManualCode {
            message: "Paste the code".to_owned(),
            placeholder: placeholder.to_owned(),
        }
    }

    fn auth_url(instructions: Option<&str>) -> AuthEvent {
        AuthEvent::AuthUrl {
            url: "https://example.test/authorize".to_owned(),
            instructions: instructions.map(str::to_owned),
        }
    }

    fn oauth_credential(access: String) -> OAuthCredential {
        OAuthCredential {
            refresh: "refresh".to_owned(),
            access,
            expires: 4_102_444_800_000.0,
            extra: serde_json::Map::new(),
        }
    }

    struct TestOAuth(AccountLogin);

    impl OAuthAuth for TestOAuth {
        fn name(&self) -> &str {
            "Login Test account"
        }

        fn login<'a>(
            &'a self,
            interaction: &'a dyn AuthInteraction,
            _options: LoginOptions<'a>,
            signal: &'a CancellationToken,
        ) -> AuthFuture<'a, OAuthCredential> {
            Box::pin(async move {
                let access = match self.0 {
                    AccountLogin::BrowserOrDevice => {
                        let method = interaction
                            .prompt(
                                select(
                                    "Sign in to Login Test:",
                                    vec![
                                        option("browser", "Sign in with browser", None),
                                        option("device", "Sign in with device code", None),
                                    ],
                                ),
                                signal.clone(),
                            )
                            .await?;
                        if method == "device" {
                            interaction.notify(AuthEvent::DeviceCode {
                                user_code: "ABCD-1234".to_owned(),
                                verification_uri: "https://example.test/device".to_owned(),
                                open_browser_on_confirm: None,
                                copy_code_on_confirm: None,
                                interval_seconds: None,
                                expires_in_seconds: None,
                            });
                            "access-device".to_owned()
                        } else {
                            interaction.notify(auth_url(Some("Finish in the browser")));
                            let code = interaction.prompt(manual_code(""), signal.clone()).await?;
                            format!("access-{code}")
                        }
                    }
                    AccountLogin::ThreeMethods => {
                        interaction.prompt(three_methods(), signal.clone()).await?;
                        interaction.notify(auth_url(None));
                        "access".to_owned()
                    }
                    AccountLogin::NoChoice => {
                        interaction.notify(auth_url(None));
                        let code = interaction.prompt(manual_code(""), signal.clone()).await?;
                        format!("access-{code}")
                    }
                    AccountLogin::ThreeMethodsReturnChoice => {
                        let method = interaction.prompt(three_methods(), signal.clone()).await?;
                        format!("access-{method}")
                    }
                    AccountLogin::BrowserOnly => {
                        let method = interaction
                            .prompt(
                                select(
                                    "Sign in to Login Test:",
                                    vec![option("browser", "Browser", None)],
                                ),
                                signal.clone(),
                            )
                            .await?;
                        interaction.notify(auth_url(None));
                        format!("access-{method}")
                    }
                    AccountLogin::CallbackWins => {
                        let prompt_signal = CancellationToken::new();
                        let pending =
                            interaction.prompt(manual_code("redirect URL"), prompt_signal.clone());
                        prompt_signal.cancel();
                        assert!(pending.await.is_err());
                        assert!(!signal.is_cancelled());
                        "callback".to_owned()
                    }
                };
                Ok(oauth_credential(access))
            })
        }

        fn refresh<'a>(
            &'a self,
            credential: &'a OAuthCredential,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, OAuthCredential> {
            Box::pin(async move { Ok(credential.clone()) })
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

    #[derive(Clone, Copy, PartialEq)]
    enum KeyLogin {
        Secret,
        Select,
        Missing,
    }

    struct TestApiKey {
        name: &'static str,
        login: KeyLogin,
    }

    impl ApiKeyAuth for TestApiKey {
        fn name(&self) -> &str {
            self.name
        }

        fn has_login(&self) -> bool {
            self.login != KeyLogin::Missing
        }

        fn login<'a>(
            &'a self,
            interaction: &'a dyn AuthInteraction,
            signal: &'a CancellationToken,
        ) -> AuthFuture<'a, ApiKeyCredential> {
            Box::pin(async move {
                let prompt = match self.login {
                    KeyLogin::Select => select(
                        "Choose credentials:",
                        vec![
                            option("first", "First", None),
                            option("second", "Second", Some("Other credentials")),
                        ],
                    ),
                    _ => AuthPrompt::Secret {
                        message: "Enter Login Test API key".to_owned(),
                        placeholder: None,
                    },
                };
                Ok(ApiKeyCredential {
                    key: Some(interaction.prompt(prompt, signal.clone()).await?),
                    env: None,
                })
            })
        }

        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn AuthContext,
            _credential: Option<&'a ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<AuthResult>> {
            Box::pin(async { Ok(None) })
        }
    }

    fn account(login: AccountLogin) -> Option<Arc<dyn OAuthAuth>> {
        Some(Arc::new(TestOAuth(login)))
    }

    fn api_key(login: KeyLogin) -> Option<Arc<dyn ApiKeyAuth>> {
        Some(Arc::new(TestApiKey {
            name: "Login Test API key",
            login,
        }))
    }

    fn both_methods() -> ProviderAuth {
        ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: account(AccountLogin::BrowserOrDevice),
        }
    }

    struct Setup {
        dir: TempDir,
        credentials: Arc<dyn CredentialStore>,
        runtime: parking_lot::Mutex<ModelRuntime>,
    }

    async fn setup_with_id(auth: ProviderAuth, provider_id: &str) -> Setup {
        let dir = TempDir::new().unwrap();
        let credentials = storage([]);
        let mut runtime = ModelRuntime::create(
            &environment(dir.path()),
            CreateModelRuntimeOptions {
                credentials: Some(credentials.clone()),
                models_path: ModelsPath::Disabled,
                allow_model_network: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut provider = ModelProvider::new(provider_id, "Login Test", auth);
        provider.models = vec![Arc::new(model(model_value(provider_id, "test-model")))];
        runtime.register_native_provider(provider).unwrap();
        Setup {
            dir,
            credentials,
            runtime: parking_lot::Mutex::new(runtime),
        }
    }

    async fn setup(auth: ProviderAuth) -> Setup {
        setup_with_id(auth, PROVIDER_ID).await
    }

    async fn run_with(
        setup: &Setup,
        args: &[&str],
        terminal: Arc<Script>,
        signal: CancellationToken,
        agent_dir: &Path,
    ) -> i32 {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let _only = ONE_LOGIN_AT_A_TIME.lock().await;
        run_auth_login(
            &args,
            AuthLoginOptions {
                runtime: &setup.runtime,
                terminal,
                app_name: APP_EXECUTABLE.into(),
                config_dir_name: ".pi".into(),
                agent_dir: agent_dir.to_owned(),
                cwd: PathBuf::from("/nonexistent-cwd"),
                device_id: Arc::new(|| "device".into()),
                signal,
                offline: false,
            },
        )
        .await
    }

    async fn run(setup: &Setup, args: &[&str], terminal: Arc<Script>) -> i32 {
        run_with(
            setup,
            args,
            terminal,
            CancellationToken::new(),
            Path::new("/nonexistent-agent-dir"),
        )
        .await
    }

    async fn stored(setup: &Setup, provider_id: &str) -> Option<Credential> {
        setup
            .credentials
            .read(provider_id, AuthOperationOptions::default())
            .await
            .unwrap()
    }

    fn access_of(credential: Option<Credential>) -> String {
        match credential {
            Some(Credential::OAuth(oauth)) => oauth.access,
            other => panic!("expected an OAuth credential, got {}", other.is_some()),
        }
    }

    fn key_of(credential: Option<Credential>) -> String {
        match credential {
            Some(Credential::ApiKey(key)) => key.key.unwrap_or_default(),
            other => panic!("expected an API key credential, got {}", other.is_some()),
        }
    }

    #[tokio::test]
    async fn requires_exactly_one_provider_and_known_options() {
        let setup = setup(both_methods()).await;
        for args in [
            &[][..],
            &["--api-key"][..],
            &["--provider", PROVIDER_ID][..],
            &[PROVIDER_ID, "extra"][..],
        ] {
            let terminal = Script::new(&[]);
            assert_eq!(run(&setup, args, terminal.clone()).await, 1);
            assert_eq!(
                terminal.errors(),
                [format!(
                    "Usage: {CLI_AUTH_COMMAND} login <provider> [--api-key] [--no-browser]"
                )]
            );
        }
    }

    #[tokio::test]
    async fn rejects_no_browser_with_api_key() {
        let setup = setup(both_methods()).await;
        let terminal = Script::new(&[]);
        assert_eq!(
            run(
                &setup,
                &[PROVIDER_ID, "--api-key", "--no-browser"],
                terminal.clone()
            )
            .await,
            1
        );
        assert_eq!(
            terminal.errors(),
            ["--no-browser only applies to account sign-in; omit it with --api-key."]
        );
    }

    #[tokio::test]
    async fn rejects_an_unknown_provider_and_lists_the_providers_with_a_login_flow() {
        let setup = setup(both_methods()).await;
        let terminal = Script::new(&[]);
        assert_eq!(run(&setup, &["nope"], terminal.clone()).await, 1);
        let errors = terminal.errors();
        assert_eq!(errors[0], "Unknown provider \"nope\".");
        assert!(errors[1].contains(PROVIDER_ID), "{errors:?}");
    }

    #[tokio::test]
    async fn requires_an_interactive_terminal_after_checking_the_arguments() {
        let setup = setup(both_methods()).await;
        let terminal = Script::with(&[], false);
        assert_eq!(run(&setup, &[PROVIDER_ID], terminal.clone()).await, 1);
        assert_eq!(
            terminal.errors(),
            [format!(
                "\"{CLI_AUTH_COMMAND} login <provider> [--api-key] [--no-browser]\" requires an interactive terminal"
            )]
        );
    }

    #[tokio::test]
    async fn signs_in_with_an_account_in_the_browser_without_asking_for_a_method() {
        let setup = setup(both_methods()).await;
        let terminal = Script::new(&["the-code"]);
        assert_eq!(run(&setup, &["login test"], terminal.clone()).await, 0);
        assert_eq!(terminal.questions(), ["Paste the code: "]);
        let lines = terminal.lines();
        assert!(
            lines.contains(
                &"Open this URL to sign in:\n  https://example.test/authorize".to_owned()
            )
        );
        assert!(lines.contains(&"Finish in the browser".to_owned()));
        assert_eq!(terminal.opened(), ["https://example.test/authorize"]);
        assert!(lines.contains(
            &format!("To use \"Sign in with device code\" instead, run \"{CLI_AUTH_COMMAND} login login-test --no-browser\"")
        ));
        assert_eq!(
            access_of(stored(&setup, PROVIDER_ID).await),
            "access-the-code"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("Logged in to Login Test."))
        );
    }

    #[tokio::test]
    async fn lists_several_other_sign_in_methods() {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: account(AccountLogin::ThreeMethods),
        })
        .await;
        let terminal = Script::new(&[]);
        assert_eq!(run(&setup, &[PROVIDER_ID], terminal.clone()).await, 0);
        assert!(terminal.lines().contains(
            &format!("Other sign-in methods: \"Device code\", \"Copy code\". Run \"{CLI_AUTH_COMMAND} login login-test --no-browser\" to choose one.")
        ));
    }

    #[tokio::test]
    async fn offers_no_other_sign_in_methods_when_the_provider_has_no_method_choice() {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: account(AccountLogin::NoChoice),
        })
        .await;
        let terminal = Script::new(&["the-code"]);
        assert_eq!(run(&setup, &[PROVIDER_ID], terminal.clone()).await, 0);
        assert_eq!(terminal.opened(), ["https://example.test/authorize"]);
        assert!(
            !terminal
                .lines()
                .iter()
                .any(|line| line.contains("--no-browser"))
        );
        assert_eq!(
            access_of(stored(&setup, PROVIDER_ID).await),
            "access-the-code"
        );
    }

    #[tokio::test]
    async fn no_browser_takes_the_only_other_sign_in_method_and_opens_nothing() {
        let setup = setup(both_methods()).await;
        let terminal = Script::new(&[]);
        assert_eq!(
            run(&setup, &[PROVIDER_ID, "--no-browser"], terminal.clone()).await,
            0
        );
        assert!(terminal.questions().is_empty());
        let lines = terminal.lines();
        assert_eq!(lines[0], "Sign in to Login Test: Sign in with device code");
        assert!(
            lines
                .contains(&"Open https://example.test/device and enter code: ABCD-1234".to_owned())
        );
        assert!(terminal.opened().is_empty());
        assert!(!lines.iter().any(|line| line.contains("--no-browser")));
        assert_eq!(
            access_of(stored(&setup, PROVIDER_ID).await),
            "access-device"
        );
    }

    #[tokio::test]
    async fn no_browser_asks_among_several_other_sign_in_methods_and_re_asks_on_an_invalid_selection()
     {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: account(AccountLogin::ThreeMethodsReturnChoice),
        })
        .await;
        let terminal = Script::new(&["7", "2"]);
        assert_eq!(
            run(&setup, &["--no-browser", PROVIDER_ID], terminal.clone()).await,
            0
        );
        let lines = terminal.lines();
        assert_eq!(
            lines[..3],
            [
                "Sign in to Login Test:",
                "  1. Device code",
                "  2. Copy code"
            ]
        );
        assert!(lines.contains(&"Enter a number from 1 to 2.".to_owned()));
        assert_eq!(access_of(stored(&setup, PROVIDER_ID).await), "access-copy");
    }

    #[tokio::test]
    async fn no_browser_keeps_a_providers_only_sign_in_method_without_opening_the_browser() {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: account(AccountLogin::BrowserOnly),
        })
        .await;
        let terminal = Script::new(&[]);
        assert_eq!(
            run(&setup, &[PROVIDER_ID, "--no-browser"], terminal.clone()).await,
            0
        );
        assert!(terminal.questions().is_empty());
        assert!(terminal.opened().is_empty());
        assert_eq!(
            access_of(stored(&setup, PROVIDER_ID).await),
            "access-browser"
        );
    }

    #[tokio::test]
    async fn asks_for_selections_during_api_key_setup() {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Select),
            oauth: None,
        })
        .await;
        let terminal = Script::new(&["2"]);
        assert_eq!(
            run(&setup, &[PROVIDER_ID, "--api-key"], terminal.clone()).await,
            0
        );
        assert_eq!(terminal.questions(), ["Select 1-2: "]);
        assert!(
            terminal
                .lines()
                .contains(&"  2. Second - Other credentials".to_owned())
        );
        assert_eq!(key_of(stored(&setup, PROVIDER_ID).await), "second");
    }

    #[tokio::test]
    async fn cancels_a_pending_prompt_without_cancelling_the_login_when_the_browser_callback_wins()
    {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: account(AccountLogin::CallbackWins),
        })
        .await;
        let terminal = Arc::new(Script {
            interactive: true,
            block_questions: true,
            ..Default::default()
        });
        assert_eq!(run(&setup, &[PROVIDER_ID], terminal.clone()).await, 0);
        assert_eq!(terminal.questions(), ["Paste the code (redirect URL): "]);
        assert_eq!(access_of(stored(&setup, PROVIDER_ID).await), "callback");
    }

    #[tokio::test]
    async fn api_key_saves_an_api_key() {
        let setup = setup(both_methods()).await;
        let terminal = Script::new(&["sk-test"]);
        assert_eq!(
            run(&setup, &[PROVIDER_ID, "--api-key"], terminal.clone()).await,
            0
        );
        assert_eq!(terminal.questions(), ["Enter Login Test API key: "]);
        assert_eq!(key_of(stored(&setup, PROVIDER_ID).await), "sk-test");
        assert!(
            terminal
                .lines()
                .iter()
                .any(|line| line.starts_with("Saved API key for Login Test."))
        );
    }

    #[tokio::test]
    async fn uses_the_api_key_login_of_providers_without_account_sign_in() {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: None,
        })
        .await;
        let terminal = Script::new(&["sk-test"]);
        assert_eq!(run(&setup, &[PROVIDER_ID], terminal.clone()).await, 0);
        assert_eq!(terminal.questions(), ["Enter Login Test API key: "]);
    }

    #[tokio::test]
    async fn api_key_fails_for_providers_without_api_key_login() {
        let setup = setup(ProviderAuth {
            api_key: None,
            oauth: account(AccountLogin::BrowserOrDevice),
        })
        .await;
        let terminal = Script::new(&[]);
        assert_eq!(
            run(&setup, &[PROVIDER_ID, "--api-key"], terminal.clone()).await,
            1
        );
        assert_eq!(
            terminal.errors(),
            ["Login Test has no API key login. Omit --api-key to sign in."]
        );
    }

    #[tokio::test]
    async fn reports_providers_configured_outside_pi() {
        let setup = setup(ProviderAuth {
            api_key: Some(Arc::new(TestApiKey {
                name: "AWS profile",
                login: KeyLogin::Missing,
            })),
            oauth: None,
        })
        .await;
        let terminal = Script::new(&[]);
        assert_eq!(run(&setup, &[PROVIDER_ID], terminal.clone()).await, 1);
        assert_eq!(
            terminal.errors(),
            [format!(
                "Login Test is configured outside {APP_EXECUTABLE} (AWS profile)."
            )]
        );
    }

    #[tokio::test]
    async fn ctrl_c_during_the_catalog_refresh_skips_it_and_keeps_the_login() {
        let controller = CancellationToken::new();
        let interrupt = controller.clone();
        let dir = TempDir::new().unwrap();
        let credentials = storage([]);
        let mut runtime = ModelRuntime::create(
            &environment(dir.path()),
            CreateModelRuntimeOptions {
                credentials: Some(credentials.clone()),
                models_path: ModelsPath::Disabled,
                allow_model_network: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut provider = ModelProvider::new(
            PROVIDER_ID,
            "Login Test",
            ProviderAuth {
                api_key: api_key(KeyLogin::Secret),
                oauth: None,
            },
        )
        .with_refresh_models({
            let armed = armed.clone();
            Arc::new(move |context| {
                let armed = armed.load(std::sync::atomic::Ordering::SeqCst);
                let interrupt = interrupt.clone();
                Box::pin(async move {
                    if armed {
                        interrupt.cancel();
                        context.signal.cancelled().await;
                    }
                    Ok(())
                })
            })
        });
        provider.models = vec![Arc::new(model(model_value(PROVIDER_ID, "test-model")))];
        runtime.register_native_provider(provider).unwrap();
        let setup = Setup {
            dir,
            credentials,
            runtime: parking_lot::Mutex::new(runtime),
        };
        let terminal = Arc::new(Script {
            interactive: true,
            arm_after_save: Some(armed),
            answers: Mutex::new(VecDeque::from(["sk-test".to_owned()])),
            ..Default::default()
        });
        let agent_dir = setup.dir.path().join("agent");
        assert_eq!(
            run_with(
                &setup,
                &[PROVIDER_ID],
                terminal.clone(),
                controller,
                &agent_dir
            )
            .await,
            0
        );
        assert!(
            terminal.lines().contains(
                &format!("Skipped the Login Test model catalog refresh; {APP_EXECUTABLE} refreshes it on next start.")
            )
        );
        assert_eq!(key_of(stored(&setup, PROVIDER_ID).await), "sk-test");
    }

    #[tokio::test]
    async fn reports_cancellation() {
        let setup = setup(ProviderAuth {
            api_key: api_key(KeyLogin::Secret),
            oauth: None,
        })
        .await;
        let controller = CancellationToken::new();
        controller.cancel();
        let terminal = Script::new(&["sk-test"]);
        assert_eq!(
            run_with(
                &setup,
                &[PROVIDER_ID],
                terminal.clone(),
                controller,
                Path::new("/nonexistent-agent-dir")
            )
            .await,
            1
        );
        assert_eq!(terminal.errors(), ["Login cancelled."]);
        assert!(stored(&setup, PROVIDER_ID).await.is_none());
    }

    async fn keeps_unrelated_mcp_servers_when_occupied(fallback: &str) {
        let setup = setup_with_id(
            ProviderAuth {
                api_key: api_key(KeyLogin::Secret),
                oauth: None,
            },
            "radius",
        )
        .await;
        let agent_dir = TempDir::new().unwrap();
        let mcp_path = agent_dir.path().join("mcp.json");
        let mut servers = serde_json::json!({
            "radius": { "command": "original-one" },
            "radius-mcp-2": { "command": "original-three" },
        });
        servers[fallback] = serde_json::json!({ "command": "original-two" });
        std::fs::write(
            &mcp_path,
            serde_json::json!({ "mcpServers": servers }).to_string(),
        )
        .unwrap();
        let terminal = Script::new(&["sk-test"]);
        assert_eq!(
            run_with(
                &setup,
                &["radius"],
                terminal.clone(),
                CancellationToken::new(),
                agent_dir.path()
            )
            .await,
            0
        );
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        let mut expected = servers.clone();
        expected["radius-mcp-3"] = serde_json::json!({ "url": "https://radius.pi.dev/mcp", "auth": { "provider": "radius" } });
        assert_eq!(written["mcpServers"], expected);
        assert!(terminal.lines().contains(&format!(
            "Added MCP server \"radius-mcp-3\" in {} to use the Login Test login.",
            mcp_path.display()
        )));
    }

    #[tokio::test]
    async fn keeps_unrelated_mcp_servers_when_radius_dash_mcp_is_occupied() {
        keeps_unrelated_mcp_servers_when_occupied("radius-mcp").await;
    }

    #[tokio::test]
    async fn keeps_unrelated_mcp_servers_when_radius_underscore_mcp_is_occupied() {
        keeps_unrelated_mcp_servers_when_occupied("radius_mcp").await;
    }

    #[tokio::test]
    async fn configures_the_radius_mcp_server_without_asking_once() {
        let setup = setup_with_id(
            ProviderAuth {
                api_key: api_key(KeyLogin::Secret),
                oauth: None,
            },
            "radius",
        )
        .await;
        let agent_dir = TempDir::new().unwrap();
        let mcp_path = agent_dir.path().join("mcp.json");
        let first = Script::new(&["sk-test"]);
        assert_eq!(
            run_with(
                &setup,
                &["radius"],
                first.clone(),
                CancellationToken::new(),
                agent_dir.path()
            )
            .await,
            0
        );
        assert_eq!(first.questions(), ["Enter Login Test API key: "]);
        assert!(first.lines().contains(&format!(
            "Added MCP server \"radius\" in {} to use the Login Test login.",
            mcp_path.display()
        )));
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert_eq!(
            written["mcpServers"]["radius"]["auth"],
            serde_json::json!({ "provider": "radius" })
        );

        let second = Script::new(&["sk-test"]);
        assert_eq!(
            run_with(
                &setup,
                &["radius"],
                second.clone(),
                CancellationToken::new(),
                agent_dir.path()
            )
            .await,
            0
        );
        assert!(
            !second
                .lines()
                .iter()
                .any(|line| line.contains("MCP server"))
        );
    }
}
