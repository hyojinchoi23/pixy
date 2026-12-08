use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_agent::types::AgentMessage;
use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, faux_assistant_message, faux_tool_call},
    types::{InputContent, Message, StopReason, ToolResultMessage},
};
use pixy_core::{
    core::{
        agent_session::{ExtensionBindings, PromptOptions},
        auth_storage::{AuthStorageBackend, InMemoryAuthStorageBackend, LockResult},
        extensions::{
            ExtensionFuture, ExtensionUIContext, NotificationLevel, SessionShutdownEvent,
            SessionShutdownReason, UiRequest, UiResponse, emit_session_shutdown_event,
        },
        mcp_servers::validate_mcp_server_config,
    },
    extensions::mcp::{
        McpExtensionOptions,
        cli::{McpCommandOptions, run_mcp_command},
        config::{LoadedMcpConfig, McpServerEntry},
        create_mcp_extension,
        oauth::McpOAuthCredentialStore,
    },
};
use serde_json::{Value, json};
use url::Url;

use crate::{
    agent_session_compaction::settings,
    oauth_mcp_server::{OAuthMcpServer, ServerOptions},
    session_support::{Harness, HarnessOptions, create_harness, factory},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Browser {
    Follow,
    Paste,
    Cancel,
}

type Notifications = Arc<Mutex<Vec<(String, Option<NotificationLevel>)>>>;

struct Ui {
    notes: Notifications,
    cancel: bool,
    pasted: Option<Arc<Mutex<Option<String>>>>,
}

impl ExtensionUIContext for Ui {
    fn notify(&self, message: &str, level: Option<NotificationLevel>) {
        self.notes.lock().push((message.to_owned(), level));
    }

    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        async move {
            let UiRequest::Input { dialog, .. } = request else {
                return Ok(UiResponse::None);
            };
            if self.cancel {
                return Ok(UiResponse::None);
            }
            match &self.pasted {
                Some(location) => loop {
                    if let Some(location) = location.lock().clone() {
                        return Ok(UiResponse::Text(location));
                    }
                    if dialog
                        .signal
                        .as_ref()
                        .is_some_and(|signal| signal.is_cancelled())
                    {
                        return Ok(UiResponse::None);
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                },
                None => {
                    match &dialog.signal {
                        Some(signal) => signal.cancelled().await,
                        None => std::future::pending().await,
                    }
                    Ok(UiResponse::None)
                }
            }
        }
        .boxed()
    }
}

struct Setup {
    harness: Harness,
    server: OAuthMcpServer,
    notifications: Notifications,
    backend: Arc<InMemoryAuthStorageBackend>,
    opened: Arc<Mutex<Vec<Url>>>,
}

impl Setup {
    fn last_note(&self) -> String {
        self.notifications
            .lock()
            .last()
            .map(|(message, _)| message.clone())
            .unwrap_or_default()
    }

    fn stored(&self) -> String {
        self.backend
            .with_lock(|input| {
                Ok(LockResult {
                    result: input.content.unwrap_or_default(),
                    next: None,
                })
            })
            .unwrap()
    }

    fn rewrite_expiry(&self, expires_at: f64) {
        self.backend
            .with_lock(|input| {
                let mut states: Value =
                    serde_json::from_str(input.content.as_deref().unwrap_or("{}")).unwrap();
                for state in states.as_object_mut().unwrap().values_mut() {
                    state["tokensExpireAt"] = json!(expires_at);
                }
                Ok(LockResult {
                    result: (),
                    next: Some(states.to_string()),
                })
            })
            .unwrap();
    }

    async fn prompt(&self, input: &str) {
        self.harness
            .session
            .prompt(input, PromptOptions::default())
            .await
            .unwrap();
    }

    async fn call_whoami(&self) -> Arc<ToolResultMessage> {
        call_whoami(&self.harness).await
    }

    async fn whoami_text(&self) -> String {
        let result = self.call_whoami().await;
        text_of(&result)
    }

    async fn shutdown(&self) -> Duration {
        let started = Instant::now();
        emit_session_shutdown_event(
            &self.harness.session.extension_runner(),
            SessionShutdownEvent {
                reason: SessionShutdownReason::Quit,
                target_session_file: None,
            },
        )
        .await;
        started.elapsed()
    }
}

fn now_ms() -> f64 {
    pixy_ai::utils::event_stream::now_ms() as f64
}

async fn setup(browser: Browser, oauth: Option<Value>) -> Setup {
    let server = OAuthMcpServer::start(ServerOptions::default()).await;
    let backend = Arc::new(InMemoryAuthStorageBackend::default());
    let mut config = json!({ "url": server.url, "exposure": "direct" });
    if let Some(oauth) = oauth {
        config["oauth"] = oauth;
    }
    let entry = McpServerEntry {
        name: "issues".to_owned(),
        config: validate_mcp_server_config("issues", &config).unwrap(),
        source: "test".to_owned(),
        scope: None,
        override_path: None,
    };
    let notifications = Notifications::default();
    let opened: Arc<Mutex<Vec<Url>>> = Arc::default();
    let pasted = (browser == Browser::Paste).then(|| Arc::new(Mutex::new(None::<String>)));
    let extension = create_mcp_extension(McpExtensionOptions {
        load_config: Some(Arc::new(move |_ctx| LoadedMcpConfig {
            servers: vec![entry.clone()],
            errors: Vec::new(),
            auto_enable_codemode: None,
            project_config: None,
        })),
        credentials: Some(Arc::new(McpOAuthCredentialStore::with_shared_backend(
            backend.clone(),
            None,
        ))),
        open_url: Some({
            let (opened, pasted) = (opened.clone(), pasted.clone());
            Arc::new(move |url: &str| {
                opened.lock().push(Url::parse(url).unwrap());
                let url = url.to_owned();
                if browser == Browser::Cancel {
                    return;
                }
                match &pasted {
                    None => {
                        tokio::spawn(async move {
                            let _ = reqwest::get(url).await;
                        });
                    }
                    Some(location) => {
                        let location = location.clone();
                        tokio::spawn(async move {
                            let client = reqwest::Client::builder()
                                .redirect(reqwest::redirect::Policy::none())
                                .build()
                                .unwrap();
                            if let Ok(response) = client.get(url).send().await {
                                let header = response
                                    .headers()
                                    .get("location")
                                    .and_then(|value| value.to_str().ok())
                                    .unwrap_or_default()
                                    .to_owned();
                                *location.lock() = Some(header);
                            }
                        });
                    }
                }
            })
        }),
        ..McpExtensionOptions::default()
    });
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(Vec::new()),
        extension_factories: vec![factory(extension)],
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings {
            ui_context: Some(Arc::new(Ui {
                notes: Arc::clone(&notifications),
                cancel: browser == Browser::Cancel,
                pasted,
            })),
            ..ExtensionBindings::default()
        })
        .await;
    Setup {
        harness,
        server,
        notifications,
        backend,
        opened,
    }
}

fn text_of(message: &ToolResultMessage) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.as_str()),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn call_whoami(harness: &Harness) -> Arc<ToolResultMessage> {
    harness.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("mcp__issues__whoami", json!({}), None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        faux_assistant_message("done", Default::default()).into(),
    ]);
    let before = harness.session.messages().len();
    harness
        .session
        .prompt("who am i", PromptOptions::default())
        .await
        .unwrap();
    harness
        .session
        .messages()
        .into_iter()
        .skip(before)
        .find_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .expect("a tool result")
}

async fn wait_for(mut condition: impl FnMut() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(condition(), "condition not reached");
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

const SIGNED_IN: &str = "Signed in to MCP server \"issues\" (1 tools).";

#[tokio::test]
async fn signs_in_through_the_browser_refreshes_expired_tokens_and_signs_out() {
    let setup = setup(Browser::Follow, None).await;

    setup.prompt("/mcp").await;
    assert!(setup.notifications.lock().iter().any(|(message, _)| message
        == "MCP servers need attention:\n  issues: needs sign-in\nRun /mcp to fix."));
    assert_eq!(
        setup.last_note(),
        "issues: needs sign-in, run /mcp login issues (direct)"
    );

    setup.prompt("/mcp login issues").await;
    assert_eq!(setup.last_note(), SIGNED_IN);
    assert_eq!(setup.server.log(), ["401 none", "register", "token code"]);
    assert!(setup.stored().contains("\"access_token\": \"access-1\""));

    assert_eq!(setup.whoami_text().await, "token access-1");

    setup.server.expire_access_tokens();
    assert_eq!(setup.whoami_text().await, "token access-2");
    let log = setup.server.log();
    assert_eq!(
        log[log.len() - 3..],
        ["401 access-1", "token refresh", "call access-2"]
    );

    setup.rewrite_expiry(now_ms() - 1_000.0);
    assert_eq!(setup.whoami_text().await, "token access-3");
    let log = setup.server.log();
    assert_eq!(log[log.len() - 2..], ["token refresh", "call access-3"]);

    setup.prompt("/mcp logout issues").await;
    assert_eq!(setup.last_note(), "Signed out of MCP server \"issues\".");
    let result = setup.call_whoami().await;
    assert!(result.is_error);
    assert_eq!(
        text_of(&result),
        "MCP server \"issues\" requires sign-in. Run /mcp to sign in."
    );
}

#[tokio::test]
async fn accepts_a_pasted_redirect_url_when_the_browser_cannot_reach_the_callback() {
    let setup = setup(Browser::Paste, None).await;

    setup.prompt("/mcp login").await;

    assert_eq!(setup.last_note(), SIGNED_IN);
    assert_eq!(setup.whoami_text().await, "token access-1");
    assert!(setup.server.log().contains(&"token code".to_owned()));
}

#[tokio::test]
async fn dismissing_the_mcp_sign_in_prompt_reports_cancellation_as_info() {
    let setup = setup(Browser::Cancel, None).await;
    setup.prompt("/mcp login issues").await;
    assert_eq!(
        setup.notifications.lock().last().cloned(),
        Some((
            "Sign-in cancelled.".to_owned(),
            Some(NotificationLevel::Info)
        ))
    );
}

async fn cancels_a_sign_in_waiting_on(path: &str) {
    let setup = setup(Browser::Follow, None).await;
    setup.server.stall(path);
    let login = setup
        .harness
        .session
        .prompt("/mcp login issues", PromptOptions::default());
    let control = async {
        wait_for(|| setup.server.stalled_count() == 1).await;
        let elapsed = setup.shutdown().await;
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    };
    let (login, ()) = tokio::join!(login, control);
    login.unwrap();
    wait_for(|| setup.server.stalled_closed(0)).await;
    assert!(
        setup
            .notifications
            .lock()
            .iter()
            .all(|(message, _)| !message.starts_with("Sign-in"))
    );
}

#[tokio::test]
async fn cancels_a_sign_in_waiting_on_the_authorization_server_metadata_when_the_session_shuts_down()
 {
    cancels_a_sign_in_waiting_on("/.well-known/oauth-authorization-server").await;
}

#[tokio::test]
async fn cancels_a_sign_in_waiting_on_the_token_endpoint_when_the_session_shuts_down() {
    cancels_a_sign_in_waiting_on("/token").await;
}

#[tokio::test]
async fn closes_the_session_without_refreshing_an_expiring_token() {
    let setup = setup(Browser::Follow, None).await;
    setup.prompt("/mcp login issues").await;
    assert_eq!(setup.last_note(), SIGNED_IN);
    setup.rewrite_expiry(now_ms() + 10_000.0);
    setup.server.stall("/token");

    let elapsed = setup.shutdown().await;

    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(setup.server.stalled_count(), 0);
    assert_eq!(setup.server.deletes(), [Some("access-1".to_owned())]);
}

#[tokio::test]
async fn uses_the_configured_callback_url_and_scope() {
    let callback = format!("http://localhost:{}/callback", free_port());
    let setup = setup(
        Browser::Follow,
        Some(json!({ "callbackUrl": callback, "scope": "issues:read" })),
    )
    .await;

    setup.prompt("/mcp login issues").await;

    assert_eq!(setup.last_note(), SIGNED_IN);
    let opened = setup.opened.lock()[0].clone();
    assert_eq!(
        param(&opened, "redirect_uri").as_deref(),
        Some(callback.as_str())
    );
    assert_eq!(param(&opened, "scope").as_deref(), Some("issues:read"));
    assert_eq!(setup.whoami_text().await, "token access-1");
}

#[tokio::test]
async fn registers_with_the_configured_client_name() {
    let named = setup(
        Browser::Follow,
        Some(json!({ "clientName": "Claude Code" })),
    )
    .await;
    named.prompt("/mcp login issues").await;
    assert_eq!(named.last_note(), SIGNED_IN);
    let names: Vec<_> = named
        .server
        .registrations()
        .iter()
        .map(|metadata| metadata["client_name"].clone())
        .collect();
    assert_eq!(names, [json!("Claude Code")]);

    let fallback = setup(Browser::Follow, None).await;
    fallback.prompt("/mcp login issues").await;
    let registrations = fallback.server.registrations();
    let names: Vec<_> = registrations
        .iter()
        .map(|metadata| metadata["client_name"].clone())
        .collect();
    assert_eq!(names, [json!(pixy_identity::APP_FALLBACK_EXECUTABLE)]);
    let types: Vec<_> = registrations
        .iter()
        .map(|metadata| metadata["application_type"].clone())
        .collect();
    assert_eq!(types, [json!("native")]);
}

#[tokio::test]
async fn adds_the_listening_port_to_a_callback_url_without_one() {
    let setup_one = setup(
        Browser::Follow,
        Some(json!({ "callbackUrl": "http://127.0.0.1/oauth/done" })),
    )
    .await;
    setup_one.prompt("/mcp login issues").await;
    assert_eq!(setup_one.last_note(), SIGNED_IN);
    let redirect = param(&setup_one.opened.lock()[0], "redirect_uri").unwrap();
    assert!(
        regex::Regex::new(r"^http://127\.0\.0\.1:\d+/oauth/done$")
            .unwrap()
            .is_match(&redirect),
        "{redirect}"
    );

    let port = free_port();
    let fixed = setup(
        Browser::Follow,
        Some(json!({ "callbackUrl": "http://127.0.0.1/oauth/done", "callbackPort": port })),
    )
    .await;
    fixed.prompt("/mcp login issues").await;
    assert_eq!(
        param(&fixed.opened.lock()[0], "redirect_uri").unwrap(),
        format!("http://127.0.0.1:{port}/oauth/done")
    );
}

async fn login_command(
    agent_dir: &Path,
    credentials: Arc<McpOAuthCredentialStore>,
    open_url: Arc<dyn Fn(&str) + Send + Sync>,
    extra: &[&str],
) -> (i32, Vec<String>) {
    let output: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut options = McpCommandOptions::new(
        crate::host_support::host_session_environment(agent_dir, agent_dir),
        agent_dir,
        agent_dir,
    );
    options.credentials = Some(credentials);
    options.open_url = Some(open_url);
    options.log = Some({
        let output = output.clone();
        Arc::new(move |line| output.lock().push(line.to_owned()))
    });
    options.error = Some({
        let output = output.clone();
        Arc::new(move |line| output.lock().push(line.to_owned()))
    });
    let mut args = vec!["login".to_owned(), "issues".to_owned()];
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    let code = run_mcp_command(args, options).await;
    let lines = output.lock().clone();
    (code, lines)
}

fn write_mcp_config(agent_dir: &Path, url: &str) {
    std::fs::write(
        agent_dir.join("mcp.json"),
        json!({ "mcpServers": { "issues": { "url": url } } }).to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn gives_up_on_mcp_login_after_the_timeout_also_while_the_authorization_server_hangs() {
    let server = OAuthMcpServer::start(ServerOptions::default()).await;
    let dir = tempfile::tempdir().unwrap();
    write_mcp_config(dir.path(), &server.url);
    let login = || async {
        login_command(
            dir.path(),
            Arc::new(McpOAuthCredentialStore::in_memory()),
            Arc::new(|_| {}),
            &["--timeout", "0.5"],
        )
        .await
    };

    let (code, output) = login().await;
    assert_eq!(code, 1);
    assert!(
        output
            .last()
            .unwrap()
            .contains("was cancelled or not completed within"),
        "{output:?}"
    );

    server.stall("/.well-known/oauth-authorization-server");
    let (code, output) = login().await;
    assert_eq!(code, 1);
    assert!(
        output
            .last()
            .unwrap()
            .contains("was cancelled or not completed within"),
        "{output:?}"
    );
}

#[tokio::test]
async fn uses_credentials_from_mcp_login_on_the_next_turn() {
    let setup = setup(Browser::Follow, None).await;
    let dir = tempfile::tempdir().unwrap();
    write_mcp_config(dir.path(), &setup.server.url);

    let (code, output) = login_command(
        dir.path(),
        Arc::new(McpOAuthCredentialStore::with_shared_backend(
            setup.backend.clone(),
            None,
        )),
        Arc::new(|url: &str| {
            let url = url.to_owned();
            tokio::spawn(async move {
                let _ = reqwest::get(url).await;
            });
        }),
        &[],
    )
    .await;
    assert_eq!(code, 0, "{output:?}");
    assert_eq!(output.last().unwrap(), SIGNED_IN);

    assert_eq!(setup.whoami_text().await, "token access-1");
}
