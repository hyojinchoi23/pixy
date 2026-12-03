use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use pixy_core::{
    core::{
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        session_environment::SessionEnvironment,
    },
    main::commands::auth_login::{AuthLoginOptions, LoginTerminal, run_auth_login},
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

impl LoginTerminal for Scripted {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn write(&self, line: &str) {
        self.lines.lock().unwrap().push(line.to_owned());
    }

    fn error(&self, line: &str) {
        self.errors.lock().unwrap().push(line.to_owned());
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
impl LoginTerminal for Blocking {
    fn interactive(&self) -> bool {
        true
    }

    fn write(&self, line: &str) {
        self.0.write(line);
    }

    fn error(&self, line: &str) {
        self.0.error(line);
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

impl LoginTerminal for Gated {
    fn interactive(&self) -> bool {
        true
    }

    fn write(&self, line: &str) {
        self.inner.write(line);
    }

    fn error(&self, line: &str) {
        self.inner.error(line);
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
        core::output_guard::OutputGuard, main::commands::auth::ProcessLoginTerminal,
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
