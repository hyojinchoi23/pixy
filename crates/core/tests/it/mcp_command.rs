use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_core::{
    config::{APP_NAME, AppConfig, CONFIG_DIR_NAME},
    core::{session_environment::SessionEnvironment, trust_manager::ProjectTrustStore},
    extensions::mcp::{
        cli::{CliLine, McpCommandOptions, run_mcp_command},
        runtime::{CreatedTransport, McpTransportFactory, ProviderToken},
    },
};
use pixy_mcp::{
    protocol::jsonrpc::{JsonRpcErrorObject, JsonRpcMessage, McpFailure},
    protocol::types::LATEST_PROTOCOL_VERSION,
    testing::create_in_memory_transport_pair,
    transports::{
        streamable_http::McpHttpError,
        transport::{McpTransport, McpTransportSendOptions},
    },
};
use serde_json::{Value, json};

fn fixture() -> String {
    format!(
        "{}/../../packages/mcp/test/fixtures/stdio-server.mjs",
        env!("CARGO_MANIFEST_DIR")
    )
}

struct Run {
    exit_code: i32,
    output: String,
    agent_dir: PathBuf,
}

fn node_dir() -> &'static str {
    static DIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let output = std::process::Command::new("node")
            .args(["-p", "require('node:path').dirname(process.execPath)"])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    })
}

fn environment(agent_dir: &Path) -> SessionEnvironment {
    let vars = crate::host_support::override_vars(
        crate::host_support::host_env_vars(),
        &[("PATH", node_dir())],
    );
    crate::host_support::environment_from(agent_dir, agent_dir, vars)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

#[derive(Default)]
struct Extras {
    provider_token: Option<ProviderToken>,
    create_transport: Option<McpTransportFactory>,
}

async fn run(
    args: &[&str],
    servers: Option<Value>,
    dir: Option<&Path>,
    extras: Extras,
) -> (Run, Option<tempfile::TempDir>) {
    let (agent_dir, guard) = match dir {
        Some(dir) => (dir.to_owned(), None),
        None => {
            let guard = tempfile::tempdir().unwrap();
            (guard.path().to_owned(), Some(guard))
        }
    };
    if let Some(servers) = servers {
        fs::write(
            agent_dir.join("mcp.json"),
            json!({ "mcpServers": servers }).to_string(),
        )
        .unwrap();
    }
    let output: Arc<Mutex<Vec<String>>> = Arc::default();
    let log: CliLine = {
        let output = output.clone();
        Arc::new(move |line| output.lock().push(line.to_owned()))
    };
    let mut options = McpCommandOptions::new(environment(&agent_dir), &agent_dir, &agent_dir);
    options.log = Some(log.clone());
    options.error = Some(log);
    options.provider_token = extras.provider_token;
    options.create_transport = extras.create_transport;
    let exit_code =
        run_mcp_command(args.iter().map(|arg| (*arg).to_owned()).collect(), options).await;
    let output = output.lock().join("\n");
    (
        Run {
            exit_code,
            output,
            agent_dir,
        },
        guard,
    )
}

fn read_config(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn servers() -> Value {
    json!({
        "fixture": { "command": "node", "args": [fixture()] },
        "broken": { "command": "pi-test-missing-mcp-server" },
        "parked": { "command": "node", "args": [fixture()], "enabled": false },
        "bad": { "args": ["no command"] },
    })
}

#[tokio::test]
async fn lists_servers_with_their_state_tools_and_errors_and_fails_while_anything_is_wrong() {
    let (result, _guard) = run(&["list"], Some(servers()), None, Extras::default()).await;
    assert_eq!(result.exit_code, 1);
    assert!(
        result
            .output
            .contains("fixture: connected, 1 tool (codemode, global)\n"),
        "{}",
        result.output
    );
    assert!(result.output.contains("  tools: echo"));
    assert!(
        result.output.contains(
            "broken: failed (codemode, global)\n  pi-test-missing-mcp-server\n  spawn pi-test-missing-mcp-server ENOENT"
        ),
        "{}",
        result.output
    );
    assert!(
        result
            .output
            .contains("parked: disabled (codemode, global)")
    );
    assert!(result.output.contains("config error: "));
    assert!(
        result
            .output
            .contains("server \"bad\" needs either \"command\"")
    );

    let (ok, _guard) = run(
        &["list"],
        Some(json!({ "fixture": servers()["fixture"] })),
        None,
        Extras::default(),
    )
    .await;
    assert_eq!(ok.exit_code, 0, "{}", ok.output);
}

#[tokio::test]
async fn prints_json_for_scripts() {
    let (result, _guard) = run(
        &["list", "--json"],
        Some(json!({ "fixture": servers()["fixture"], "parked": servers()["parked"] })),
        None,
        Extras::default(),
    )
    .await;
    assert_eq!(result.exit_code, 0, "{}", result.output);
    let parsed: Value = serde_json::from_str(&result.output).unwrap();
    let summary: Vec<Value> = parsed["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|server| json!({ "name": server["name"], "state": server["state"], "tools": server["tools"] }))
        .collect();
    assert_eq!(
        summary,
        vec![
            json!({ "name": "fixture", "state": "connected", "tools": ["echo"] }),
            json!({ "name": "parked", "state": "disabled", "tools": [] }),
        ]
    );
}

#[tokio::test]
async fn rejects_unknown_servers_and_servers_without_oauth_for_login_and_logout() {
    let (result, _guard) = run(&["login", "nope"], Some(servers()), None, Extras::default()).await;
    assert_eq!(result.exit_code, 1);
    assert_eq!(
        result.output,
        "No MCP server named \"nope\". Configured: fixture, broken, parked."
    );
    let (result, _guard) = run(
        &["logout", "fixture"],
        Some(servers()),
        None,
        Extras::default(),
    )
    .await;
    assert_eq!(result.exit_code, 1);
    assert_eq!(
        result.output,
        "MCP server \"fixture\" does not use OAuth. Only HTTP servers without an Authorization header do."
    );
    let (result, _guard) = run(&["frobnicate"], Some(servers()), None, Extras::default()).await;
    assert_eq!(result.exit_code, 1);
}

#[tokio::test]
async fn suggests_a_configured_server_for_a_mistyped_name() {
    let (result, _guard) = run(
        &["login", "fixtures"],
        Some(servers()),
        None,
        Extras::default(),
    )
    .await;
    assert_eq!(
        result.output,
        "No MCP server named \"fixtures\". Did you mean \"fixture\"? Configured: fixture, broken, parked."
    );
}

fn token_checking_transport(valid: String) -> McpTransportFactory {
    Arc::new(move |_entry, _cwd, auth| {
        let valid = valid.clone();
        async move {
            let token = match auth {
                Some(auth) => auth.token().await,
                None => None,
            };
            let pair = create_in_memory_transport_pair();
            let server = pair.server.clone();
            let accepted = token.as_deref() == Some(valid.as_str());
            let _ = pair.server.on_message(Arc::new(move |message| {
                let JsonRpcMessage::Request(request) = message else {
                    return;
                };
                let response = match request.method.as_str() {
                    "initialize" => JsonRpcMessage::success(
                        request.id.clone(),
                        json!({
                            "protocolVersion": LATEST_PROTOCOL_VERSION,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "fake", "version": "1" },
                        }),
                    ),
                    "tools/list" => JsonRpcMessage::success(
                        request.id.clone(),
                        json!({ "tools": [{ "name": "echo", "inputSchema": { "type": "object" } }] }),
                    ),
                    _ => JsonRpcMessage::failure(
                        request.id.clone(),
                        JsonRpcErrorObject { code: -32601, message: "no".into(), data: None },
                    ),
                };
                let server = server.clone();
                tokio::spawn(async move {
                    let _ = server.send(response, McpTransportSendOptions::default()).await;
                });
            }));
            pair.server.start().await.map_err(|error| error.message())?;
            let transport: Arc<dyn McpTransport> = if accepted {
                Arc::new(pair.client)
            } else {
                Arc::new(Rejecting(pair.client))
            };
            Ok(CreatedTransport::new(transport))
        }
        .boxed()
    })
}

struct Rejecting(pixy_mcp::testing::InMemoryTransport);

impl McpTransport for Rejecting {
    fn start(&self) -> futures::future::BoxFuture<'_, Result<(), McpFailure>> {
        self.0.start()
    }

    fn send(
        &self,
        _message: JsonRpcMessage,
        _options: McpTransportSendOptions,
    ) -> futures::future::BoxFuture<'_, Result<(), McpFailure>> {
        async { Err(McpFailure::Http(McpHttpError::auth_required(None, ""))) }.boxed()
    }

    fn close(&self) -> futures::future::BoxFuture<'_, ()> {
        self.0.close()
    }

    fn on_message(
        &self,
        listener: pixy_mcp::transports::transport::McpTransportMessageListener,
    ) -> pixy_mcp::abort::Dispose {
        self.0.on_message(listener)
    }

    fn on_error(
        &self,
        listener: pixy_mcp::transports::transport::McpTransportErrorListener,
    ) -> pixy_mcp::abort::Dispose {
        self.0.on_error(listener)
    }

    fn on_close(
        &self,
        listener: pixy_mcp::transports::transport::McpTransportCloseListener,
    ) -> pixy_mcp::abort::Dispose {
        self.0.on_close(listener)
    }
}

#[tokio::test]
async fn sends_the_token_of_the_provider_named_by_auth_provider() {
    let radius = json!({ "radius": { "url": "https://radius.example/mcp", "auth": { "provider": "radius" } } });
    let requested: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = requested.clone();
    let token: ProviderToken = Arc::new(move |provider| {
        seen.lock().push(provider);
        async { Some("issued".to_owned()) }.boxed()
    });
    let (signed_in, _guard) = run(
        &["list"],
        Some(radius.clone()),
        None,
        Extras {
            provider_token: Some(token),
            create_transport: Some(token_checking_transport("issued".to_owned())),
        },
    )
    .await;
    assert_eq!(signed_in.exit_code, 0, "{}", signed_in.output);
    assert!(
        signed_in.output.contains("radius: connected, 1 tool"),
        "{}",
        signed_in.output
    );
    assert!(requested.lock().contains(&"radius".to_owned()));

    let none: ProviderToken = Arc::new(|_| async { None }.boxed());
    let (signed_out, _guard) = run(
        &["list"],
        Some(radius.clone()),
        None,
        Extras {
            provider_token: Some(none),
            create_transport: Some(token_checking_transport("issued".to_owned())),
        },
    )
    .await;
    assert_eq!(signed_out.exit_code, 1);
    assert!(
        signed_out
            .output
            .contains("radius: needs sign-in (codemode, global)"),
        "{}",
        signed_out.output
    );
    assert!(
        signed_out
            .output
            .contains(&format!("  sign in with: /login radius in {APP_NAME}"))
    );

    for command in ["login", "logout"] {
        let (result, _guard) = run(
            &[command, "radius"],
            Some(radius.clone()),
            None,
            Extras::default(),
        )
        .await;
        assert_eq!(result.exit_code, 1);
        assert_eq!(
            result.output,
            format!(
                "MCP server \"radius\" uses the credentials of provider \"radius\". Run \"{APP_NAME} auth {command} radius\"."
            )
        );
    }
}

#[tokio::test]
async fn reports_options_as_typed() {
    let (result, _guard) = run(&["list", "-l"], Some(servers()), None, Extras::default()).await;
    assert!(result.output.contains("Unknown option -l."));
}

#[tokio::test]
async fn restricts_login_and_logout_to_project_servers_with_local() {
    let (added, _guard) = run(
        &["add", "-l", "local", "--", "node", "server.js"],
        Some(servers()),
        None,
        Extras::default(),
    )
    .await;
    let agent_dir = added.agent_dir.clone();
    ProjectTrustStore::new(&environment(&agent_dir), &agent_dir)
        .set(&agent_dir, Some(true))
        .unwrap();

    let (result, _) = run(
        &["logout", "-l", "local"],
        None,
        Some(&agent_dir),
        Extras::default(),
    )
    .await;
    assert_eq!(result.exit_code, 1);
    assert_eq!(
        result.output,
        "MCP server \"local\" does not use OAuth. Only HTTP servers without an Authorization header do."
    );
    let (result, _) = run(
        &["login", "-l", "fixture"],
        None,
        Some(&agent_dir),
        Extras::default(),
    )
    .await;
    assert_eq!(result.exit_code, 1);
    assert_eq!(
        result.output,
        format!(
            "MCP server \"fixture\" is defined in {}, not in the project; omit --local.",
            agent_dir.join("mcp.json").display()
        )
    );
}

#[tokio::test]
async fn adds_stdio_servers_and_passes_options_after_the_command_through() {
    let (added, _guard) = run(
        &[
            "add", "--env", "A=1", "--env", "B=x=y", "files", "--", "npx", "-y", "server",
            "--root", ".",
        ],
        None,
        None,
        Extras::default(),
    )
    .await;
    assert_eq!(added.exit_code, 0, "{}", added.output);
    assert!(added.output.contains("Added global MCP server \"files\""));
    assert_eq!(
        read_config(&added.agent_dir.join("mcp.json")),
        json!({ "mcpServers": { "files": { "command": "npx", "args": ["-y", "server", "--root", "."], "env": { "A": "1", "B": "x=y" } } } })
    );
    let (replaced, _) = run(
        &["add", "files", "node", "server.js", "--port", "1"],
        None,
        Some(&added.agent_dir),
        Extras::default(),
    )
    .await;
    assert!(
        replaced
            .output
            .contains("Replaced global MCP server \"files\"")
    );
    assert_eq!(
        read_config(&added.agent_dir.join("mcp.json")),
        json!({ "mcpServers": { "files": { "command": "node", "args": ["server.js", "--port", "1"] } } })
    );
}

#[tokio::test]
async fn adds_http_servers_and_keeps_other_content_of_the_file() {
    let (result, _guard) = run(
        &[
            "add",
            "docs",
            "--url",
            "https://example.com/mcp",
            "--bearer-token-env-var",
            "DOCS_TOKEN",
            "--header",
            "X-Team=core",
            "--exposure",
            "direct",
            "--description",
            "Product docs",
        ],
        Some(json!({ "fixture": servers()["fixture"] })),
        None,
        Extras::default(),
    )
    .await;
    assert_eq!(result.exit_code, 0, "{}", result.output);
    assert!(!result.output.contains("mcp login"));
    assert_eq!(
        read_config(&result.agent_dir.join("mcp.json")),
        json!({ "mcpServers": {
            "fixture": servers()["fixture"],
            "docs": {
                "url": "https://example.com/mcp",
                "headers": { "X-Team": "core", "Authorization": "Bearer ${DOCS_TOKEN}" },
                "exposure": "direct",
                "description": "Product docs",
            },
        } })
    );
    let (oauth, _) = run(
        &[
            "add",
            "sentry",
            "--url",
            "https://mcp.sentry.dev/mcp",
            "--oauth-client-id",
            "pi",
            "--oauth-client-name",
            "Claude Code",
        ],
        None,
        Some(&result.agent_dir),
        Extras::default(),
    )
    .await;
    assert!(oauth.output.contains(&format!(
        "If it requires sign-in: {APP_NAME} mcp login sentry"
    )));
    let config = read_config(&result.agent_dir.join("mcp.json"));
    assert_eq!(
        config["mcpServers"]["sentry"],
        json!({ "url": "https://mcp.sentry.dev/mcp", "oauth": { "clientId": "pi", "clientName": "Claude Code" } })
    );
    run(
        &[
            "add",
            "linear",
            "--url",
            "https://mcp.linear.app/mcp",
            "--oauth-client-registration",
            "dcr",
        ],
        None,
        Some(&result.agent_dir),
        Extras::default(),
    )
    .await;
    let config = read_config(&result.agent_dir.join("mcp.json"));
    assert_eq!(
        config["mcpServers"]["linear"],
        json!({ "url": "https://mcp.linear.app/mcp", "oauth": { "clientRegistration": "dcr" } })
    );
}

#[tokio::test]
async fn rejects_invalid_add_invocations_without_writing() {
    let cases: Vec<Vec<&str>> = vec![
        vec!["add", "x"],
        vec!["add", "x", "--url", "https://example.com", "--", "cmd"],
        vec!["add", "bad name", "--", "cmd"],
        vec!["add", "x", "--url", "ftp://example.com"],
        vec!["add", "x", "--env", "A=1", "--url", "https://example.com"],
        vec!["add", "x", "--header", "A=1", "--", "cmd"],
        vec!["add", "x", "--env", "NOVALUE", "--", "cmd"],
        vec!["add", "x", "--exposure", "loud", "--", "cmd"],
        vec![
            "add",
            "x",
            "--url",
            "https://example.com",
            "--oauth-client-registration",
            "maybe",
        ],
    ];
    for args in cases {
        let (result, _guard) = run(&args, None, None, Extras::default()).await;
        assert_eq!(result.exit_code, 1, "{}", args.join(" "));
        assert!(
            !result.agent_dir.join("mcp.json").exists(),
            "{}",
            args.join(" ")
        );
    }
}

#[tokio::test]
async fn adds_and_removes_project_servers() {
    let (added, _guard) = run(
        &["add", "-l", "local", "--", "node", "server.js"],
        None,
        None,
        Extras::default(),
    )
    .await;
    assert!(added.output.contains("The project is not trusted"));
    let project_config = added.agent_dir.join(CONFIG_DIR_NAME).join("mcp.json");
    assert_eq!(
        read_config(&project_config),
        json!({ "mcpServers": { "local": { "command": "node", "args": ["server.js"] } } })
    );
    let (wrong_scope, _) = run(
        &["remove", "local"],
        None,
        Some(&added.agent_dir),
        Extras::default(),
    )
    .await;
    assert_eq!(wrong_scope.exit_code, 1);
    assert!(
        wrong_scope.output.contains(&format!(
            "It is defined in {}; use --local.",
            project_config.display()
        )),
        "{}",
        wrong_scope.output
    );
    let (removed, _) = run(
        &["remove", "local", "--local"],
        None,
        Some(&added.agent_dir),
        Extras::default(),
    )
    .await;
    assert_eq!(removed.exit_code, 0);
    assert!(
        removed
            .output
            .contains("Removed project MCP server \"local\"")
    );
    assert_eq!(read_config(&project_config), json!({ "mcpServers": {} }));
}

#[tokio::test]
async fn removes_global_servers() {
    let (result, _guard) = run(
        &["remove", "broken"],
        Some(servers()),
        None,
        Extras::default(),
    )
    .await;
    assert_eq!(result.exit_code, 0);
    let config = read_config(&result.agent_dir.join("mcp.json"));
    let names: Vec<&String> = config["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(names, ["fixture", "parked", "bad"]);
    let (missing, _) = run(
        &["remove", "broken"],
        None,
        Some(&result.agent_dir),
        Extras::default(),
    )
    .await;
    assert_eq!(missing.exit_code, 1);
    assert!(
        missing
            .output
            .contains("No global MCP server named \"broken\"")
    );
}

#[tokio::test]
async fn reaches_http_servers_through_the_global_http_proxy_and_honors_no_proxy() {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0_u8; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let _ = sent.send(text.lines().next().unwrap_or("").to_owned());
            let _ = stream.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("settings.json"),
        json!({"httpProxy": format!("http://127.0.0.1:{port}")}).to_string(),
    )
    .unwrap();

    let (result, _guard) = run(
        &["list"],
        Some(json!({"remote": {"url": "http://mcp.invalid:8080/mcp"}})),
        Some(dir.path()),
        Extras::default(),
    )
    .await;

    assert_eq!(result.exit_code, 1, "{}", result.output);
    let line = received
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(line, "CONNECT mcp.invalid:8080 HTTP/1.1");
}

#[tokio::test]
async fn ignores_the_http_settings_of_an_untrusted_project() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join(".pixy");
    fs::create_dir_all(&project_dir).unwrap();
    fs::write(
        project_dir.join("settings.json"),
        json!({"httpIdleTimeoutMs": -1}).to_string(),
    )
    .unwrap();

    let (result, _guard) = run(
        &["list", "--json"],
        Some(json!({})),
        Some(dir.path()),
        Extras::default(),
    )
    .await;

    assert_eq!(result.exit_code, 0, "{}", result.output);
}
