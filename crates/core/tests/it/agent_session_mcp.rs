use std::{collections::VecDeque, fs, path::PathBuf, pin::pin, sync::Arc, time::Duration};

use futures::{FutureExt, future::BoxFuture};
use parking_lot::Mutex;
use pixy_agent::types::AgentMessage;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_tool_call,
    },
    types::{InputContent, Message, StopReason, ToolResultMessage},
    utils::transcript::get_current_tools,
};
use pixy_core::{
    cli::args::parse_args,
    core::{
        agent_session::{ExtensionBindings, PromptOptions},
        extensions::{
            ExtensionMode, ExtensionUIContext, McpToolIdentity, NotificationLevel, ToolCallEvent,
            ToolInvocation, ToolNamespace,
        },
        mcp_servers::validate_mcp_server_config,
        sdk::{ToolSelectionOptions, resolve_tool_selection},
        session_environment::SessionEnvironment,
        settings_manager::SettingsManager,
        settings_schema::Settings,
    },
    extensions::{
        codemode::create_codemode_extension,
        mcp::{
            MCP_SERVERS_SECTION, McpExtensionOptions,
            config::{
                LoadMcpConfigOptions, LoadedMcpConfig, McpExposure, McpServerEntry, load_mcp_config,
            },
            create_mcp_extension,
            oauth::McpOAuthCredentialStore,
            runtime::CreatedTransport,
            tools::{McpToolDefinitionOptions, create_mcp_tool_definition},
            ui::{ManageFn, McpManagerHost, McpMenu, McpUi, MenuBuilder, Subscribe},
        },
        tool_search::create_tool_search_extension,
    },
};
use pixy_mcp::{
    abort::AbortSignal,
    auth_provider::FailingMcpFetch,
    naming::create_mcp_tool_name,
    protocol::{
        jsonrpc::{JsonRpcMessage, JsonRpcRequest},
        types::LATEST_PROTOCOL_VERSION,
    },
    testing::{InMemoryTransport, create_in_memory_transport_pair},
    transports::transport::{McpTransport, McpTransportSendOptions},
};
use serde_json::{Value, json};

use crate::{
    agent_session_compaction::settings,
    session_support::{Harness, HarnessOptions, create_harness, factory, text_result, text_tool},
};

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
const SLOW_RESOURCE_SERVER: &str = "slow";

fn server_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "search",
            "description": "Search the docs.",
            "inputSchema": { "type": "object", "properties": { "query": { "type": "string" } }, "required": ["query"] },
            "outputSchema": { "type": "object", "properties": { "hits": { "type": "array", "items": { "type": "string" } } }, "required": ["hits"] },
        }),
        json!({
            "name": "fail",
            "description": "Always fails.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "title": "Fail", "destructiveHint": true, "readOnlyHint": false, "idempotentHint": "yes" },
        }),
        json!({ "name": "shot", "description": "Returns an image.", "inputSchema": { "type": "object", "properties": {} } }),
    ]
}

type ListTools = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;

#[derive(Clone, Copy, Default)]
enum Delay {
    #[default]
    None,
    Millis(u64),
    Never,
}

#[derive(Clone, Default)]
struct FakeOptions {
    list_tools: Option<ListTools>,
    resources: bool,
    instructions: Option<String>,
    initialize_delay: Delay,
}

fn respond(
    request: &JsonRpcRequest,
    calls: &Arc<Mutex<Vec<String>>>,
    options: &FakeOptions,
) -> Value {
    match request.method.as_str() {
        "initialize" => {
            let mut capabilities = json!({ "tools": {} });
            if options.resources {
                capabilities["resources"] = json!({});
            }
            let mut result = json!({
                "protocolVersion": LATEST_PROTOCOL_VERSION,
                "capabilities": capabilities,
                "serverInfo": { "name": "docs", "version": "1.0.0" },
            });
            if let Some(instructions) = &options.instructions {
                result["instructions"] = json!(instructions);
            }
            result
        }
        "tools/list" => {
            let tools = options
                .list_tools
                .as_ref()
                .map_or_else(server_tools, |list| list());
            json!({ "tools": tools })
        }
        "resources/list" => json!({ "resources": [
            { "uri": "docs://intro", "name": "intro", "mimeType": "text/markdown", "_meta": { "x": 1 } },
            { "uri": "ui://docs/viewer", "name": "viewer", "mimeType": "text/html;profile=mcp-app" },
        ] }),
        "resources/templates/list" => json!({ "resourceTemplates": [
            { "uriTemplate": "docs://pages/{slug}", "name": "page", "icons": [{ "src": "data:image/png;base64,AAAA" }] },
        ] }),
        "resources/read" => {
            let uri = request
                .params
                .as_ref()
                .and_then(|params| params["uri"].as_str())
                .unwrap_or_default()
                .to_owned();
            calls.lock().push(format!("read:{uri}"));
            json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": format!("# {uri}") }] })
        }
        "tools/call" => {
            let params = request.params.clone().unwrap_or(Value::Null);
            let name = params["name"].as_str().unwrap_or_default().to_owned();
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            calls.lock().push(format!("{name}:{arguments}"));
            match name.as_str() {
                "search" => {
                    let query = arguments["query"].as_str().unwrap_or_default();
                    let hits = [format!("{query} guide"), format!("{query} faq")];
                    json!({ "content": [{ "type": "text", "text": hits.join("\n") }], "structuredContent": { "hits": hits } })
                }
                "shot" => {
                    json!({ "content": [{ "type": "image", "data": TINY_PNG_BASE64, "mimeType": "image/png" }] })
                }
                _ => {
                    json!({ "content": [{ "type": "text", "text": "server exploded" }], "isError": true })
                }
            }
        }
        _ => json!({}),
    }
}

fn create_fake_server(
    calls: &Arc<Mutex<Vec<String>>>,
    options: &FakeOptions,
    servers: &Arc<Mutex<Vec<InMemoryTransport>>>,
) -> Arc<dyn McpTransport> {
    let pair = create_in_memory_transport_pair();
    servers.lock().push(pair.server.clone());
    let server = pair.server.clone();
    let (calls, options) = (calls.clone(), options.clone());
    let _ = pair.server.on_message(Arc::new(move |message| {
        let JsonRpcMessage::Request(request) = message else {
            return;
        };
        let result = respond(&request, &calls, &options);
        let server = server.clone();
        let delay = if request.method == "initialize" {
            options.initialize_delay
        } else {
            Delay::None
        };
        tokio::spawn(async move {
            match delay {
                Delay::None => {}
                Delay::Millis(millis) => tokio::time::sleep(Duration::from_millis(millis)).await,
                Delay::Never => return,
            }
            let _ = server
                .send(
                    JsonRpcMessage::success(request.id.clone(), result),
                    McpTransportSendOptions::default(),
                )
                .await;
        });
    }));
    let start = pair.server.clone();
    tokio::spawn(async move {
        let _ = start.start().await;
    });
    Arc::new(pair.client)
}

struct TestUi(Arc<Mutex<Vec<String>>>);

impl ExtensionUIContext for TestUi {
    fn notify(&self, message: &str, _level: Option<NotificationLevel>) {
        self.0.lock().push(message.to_owned());
    }
}

#[derive(Default)]
struct ManagerUi {
    choices: Mutex<VecDeque<Option<&'static str>>>,
    menus: Mutex<Vec<McpMenu>>,
    statuses: Mutex<Vec<(String, String)>>,
}

impl McpUi for ManagerUi {
    fn menu(
        &self,
        build: MenuBuilder,
        _subscribe: Option<Subscribe>,
    ) -> BoxFuture<'static, Option<String>> {
        let menu = build();
        let choice = self.choices.lock().pop_front().expect("unexpected menu");
        if let Some(choice) = choice {
            assert!(
                menu.items.iter().any(|item| item.value == choice),
                "{menu:#?}"
            );
        }
        self.menus.lock().push(menu);
        std::future::ready(choice.map(str::to_owned)).boxed()
    }

    fn status(&self, title: &str, message: &str, _on_cancel: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.statuses
            .lock()
            .push((title.to_owned(), message.to_owned()));
    }

    fn redirect_url(
        &self,
        _title: &str,
        _authorization_url: &str,
        _signal: AbortSignal,
    ) -> BoxFuture<'static, Option<String>> {
        panic!("unexpected redirect prompt");
    }
}

struct ManagerHost(Arc<ManagerUi>);

impl McpManagerHost for ManagerHost {
    fn show(&self, manage: ManageFn) -> BoxFuture<'static, Result<(), String>> {
        let manage = manage(self.0.clone());
        async move {
            manage.await;
            Ok(())
        }
        .boxed()
    }
}

const MANAGER_SERVER_URL: &str = "https://mcp.example.com/mcp";

struct ManagerHarness {
    harness: Harness,
    ui: Arc<ManagerUi>,
    credentials: Arc<McpOAuthCredentialStore>,
    transports: Arc<Mutex<Vec<InMemoryTransport>>>,
    global_config: PathBuf,
    project_config: PathBuf,
    _dir: tempfile::TempDir,
}

impl ManagerHarness {
    async fn new(enabled: bool, oauth: Option<Value>) -> Self {
        Self::with_search(enabled, oauth, false).await
    }

    async fn with_search(enabled: bool, oauth: Option<Value>, with_search: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let agent_dir = dir.path().join("agent");
        let cwd = dir.path().join("project");
        let global_config = agent_dir.join("mcp.json");
        let project_config = cwd.join(".pixy/mcp.json");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(project_config.parent().unwrap()).unwrap();
        let mut config = json!({ "url": MANAGER_SERVER_URL, "enabled": enabled });
        if with_search {
            config["exposure"] = json!("direct");
            config["toolExposure"] = json!({ "fail": "direct", "shot": "hidden" });
        }
        if let Some(oauth) = oauth {
            config["oauth"] = oauth;
        }
        fs::write(
            &global_config,
            json!({ "mcpServers": { "docs": config } }).to_string(),
        )
        .unwrap();
        fs::write(&project_config, "{}").unwrap();
        let ui = Arc::new(ManagerUi::default());
        let credentials = Arc::new(McpOAuthCredentialStore::in_memory());
        let transports = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mcp = create_mcp_extension(McpExtensionOptions {
            load_config: Some(Arc::new(move |_| {
                load_mcp_config(&LoadMcpConfigOptions {
                    agent_dir: agent_dir.clone(),
                    cwd: cwd.clone(),
                    project_trusted: true,
                    config_dir_name: ".pixy".to_owned(),
                })
            })),
            create_transport: Some({
                let transports = transports.clone();
                Arc::new(move |_, _, _| {
                    let transport =
                        create_fake_server(&calls, &FakeOptions::default(), &transports);
                    std::future::ready(Ok(CreatedTransport::new(transport))).boxed()
                })
            }),
            credentials: Some(credentials.clone()),
            manager: Some(Arc::new(ManagerHost(ui.clone()))),
            fetch: Some(Arc::new(FailingMcpFetch("test fetch".to_owned()))),
            ..Default::default()
        });
        let mut extension_factories = vec![factory(mcp)];
        if with_search {
            extension_factories.push(factory(create_tool_search_extension()));
        }
        let harness = create_harness(HarnessOptions {
            extension_factories,
            settings: with_search.then(|| settings(json!({"toolMode": "direct"}))),
            ..Default::default()
        })
        .await;
        harness
            .session
            .bind_extensions(ExtensionBindings {
                mode: Some(ExtensionMode::Tui),
                ..Default::default()
            })
            .await;
        if enabled {
            wait_for(|| {
                tool_names(&harness)
                    .iter()
                    .any(|name| name == "mcp__docs__search")
            })
            .await;
        }
        Self {
            harness,
            ui,
            credentials,
            transports,
            global_config,
            project_config,
            _dir: dir,
        }
    }

    async fn select(&self, choices: &[Option<&'static str>]) -> Vec<McpMenu> {
        self.ui.choices.lock().extend(choices.iter().copied());
        let runner = self.harness.session.extension_runner();
        let command = runner.get_command("mcp").unwrap();
        (command.command.options.handler)((String::new(), runner.create_command_context()))
            .await
            .unwrap();
        assert!(self.ui.choices.lock().is_empty());
        std::mem::take(&mut *self.ui.menus.lock())
    }
}

fn menu_items(menu: &McpMenu) -> Vec<(&str, &str)> {
    menu.items
        .iter()
        .map(|item| (item.value.as_str(), item.label.as_str()))
        .collect()
}

const CONNECTED_SERVER_MENU: [(&str, &str); 6] = [
    ("tools", "Tools"),
    ("reconnect", "Reconnect"),
    ("signout", "Sign out"),
    ("exposure", "Exposure"),
    ("disable", "Disable"),
    ("disable-project", "Disable in this project"),
];

#[tokio::test]
async fn exposure_change_then_search_preserves_declaration_and_callable_order() {
    let manager = ManagerHarness::with_search(true, None, true).await;
    let harness = &manager.harness;
    assert_eq!(active(harness), ["mcp__docs__search", "mcp__docs__fail"]);
    harness.set_responses(vec![text("before")]);
    prompt(harness, "before the exposure change").await;

    manager
        .select(&[Some("docs"), Some("exposure"), Some("deferred"), None, None])
        .await;
    assert_eq!(active(harness), ["mcp__docs__fail", "tool_search"]);
    load_docs_search(harness).await;
    assert_eq!(
        active(harness),
        ["mcp__docs__fail", "tool_search", "mcp__docs__search"]
    );
    assert_eq!(
        harness.session.get_callable_tool_names(),
        ["mcp__docs__search", "mcp__docs__fail"]
    );
    assert_eq!(current_declarations(harness), active(harness));
    assert_eq!(
        system_messages(harness)
            .iter()
            .flat_map(|message| message["toolsRemoved"].as_array().into_iter().flatten())
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["mcp__docs__search"]
    );
}

#[tokio::test]
async fn manager_menu_saves_enable_and_disable_to_the_selected_scope() {
    for (action, initially_enabled, project) in [
        ("enable", false, false),
        ("enable-project", false, true),
        ("disable", true, false),
        ("disable-project", true, true),
    ] {
        let manager = ManagerHarness::new(initially_enabled, None).await;
        let menus = manager
            .select(&[Some("docs"), Some(action), None, None])
            .await;
        let expected_items = if initially_enabled {
            CONNECTED_SERVER_MENU.as_slice()
        } else {
            &[
                ("enable", "Enable"),
                ("enable-project", "Enable in this project"),
            ]
        };
        assert_eq!(menu_items(&menus[1]), expected_items);
        assert_eq!(menus[1].selected.as_deref(), Some(expected_items[0].0));
        let expected_global = if project {
            json!({ "url": MANAGER_SERVER_URL, "enabled": initially_enabled })
        } else if initially_enabled {
            json!({ "url": MANAGER_SERVER_URL, "enabled": false })
        } else {
            json!({ "url": MANAGER_SERVER_URL })
        };
        let expected_project = if project {
            json!({ "mcpServers": { "docs": { "enabled": !initially_enabled } } })
        } else {
            json!({})
        };
        for (path, expected) in [
            (
                &manager.global_config,
                json!({ "mcpServers": { "docs": expected_global } }),
            ),
            (&manager.project_config, expected_project),
        ] {
            let saved: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(saved, expected, "{action}: {}", path.display());
        }
    }
}

#[tokio::test]
async fn manager_menu_shows_tools_changes_exposure_signs_out_and_reconnects() {
    let manager = ManagerHarness::new(
        true,
        Some(json!({
            "clientId": "test-client",
            "clientSecret": "${PIXY_MCP_MENU_TEST_MISSING_SECRET}",
        })),
    )
    .await;
    let store = manager.credentials.for_server("docs", MANAGER_SERVER_URL);
    store
        .save(
            serde_json::from_value(json!({
                "serverUrl": MANAGER_SERVER_URL,
                "tokens": { "access_token": "test-key", "token_type": "Bearer" },
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let menus = manager
        .select(&[
            Some("docs"),
            Some("tools"),
            None,
            Some("exposure"),
            Some("direct"),
            Some("signout"),
            Some("signin"),
            Some("reconnect"),
            None,
            None,
        ])
        .await;
    assert_eq!(menu_items(&menus[1]), CONNECTED_SERVER_MENU);
    assert_eq!(menus[2].title, "Tools of docs");
    assert_eq!(
        menu_items(&menus[2]),
        [("search", "search"), ("fail", "fail"), ("shot", "shot")]
    );
    assert_eq!(
        menus[2].items[0].description.as_deref(),
        Some("Search the docs.")
    );
    assert_eq!(menus[4].title, "Exposure of docs");
    assert_eq!(
        menu_items(&menus[4]),
        [
            ("codemode", "✓ codemode"),
            ("deferred", "  deferred"),
            ("direct", "  direct")
        ]
    );
    assert_eq!(menus[5].items[3].description.as_deref(), Some("direct"));
    assert_eq!(
        menu_items(&menus[6]),
        [
            ("signin", "Sign in"),
            ("reconnect", "Reconnect"),
            ("exposure", "Exposure"),
            ("disable", "Disable"),
            ("disable-project", "Disable in this project"),
        ]
    );
    assert_eq!(
        menus[7].error.as_deref(),
        Some(concat!(
            "Sign-in failed: Failed to resolve MCP server \"docs\" oauth.clientSecret",
            " from environment variable: PIXY_MCP_MENU_TEST_MISSING_SECRET",
        )),
    );
    assert_eq!(
        manager.ui.statuses.lock().as_slice(),
        [(
            "Sign in to docs".to_owned(),
            "Contacting the authorization server…".to_owned()
        )]
    );
    assert!(
        manager
            .credentials
            .tokens("docs", MANAGER_SERVER_URL)
            .is_none()
    );
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(&manager.global_config).unwrap()).unwrap();
    assert_eq!(saved["mcpServers"]["docs"]["exposure"], "direct");
    wait_for(|| manager.transports.lock().len() == 2).await;
}

#[derive(Default)]
struct SetupOptions {
    auto_enable_codemode: Option<bool>,
    settings: Option<Settings>,
    built_in_tools: Option<Vec<String>>,
    allowed_tool_names: Option<Vec<String>>,
    excluded_tool_names: Option<Vec<String>>,
    session_manager: Option<pixy_core::core::session_manager::SharedSession>,
    wait_for_tools: Option<bool>,
    tool_exposure: Option<Value>,
    resources: bool,
    without_tool_search: bool,
    description: Option<String>,
    instructions: Option<String>,
    list_tools: Option<ListTools>,
    second_resource_server: Option<&'static str>,
    extension_factories: Vec<crate::session_support::Factory>,
}

struct Mcp {
    harness: Harness,
    calls: Arc<Mutex<Vec<String>>>,
    servers: Arc<Mutex<Vec<InMemoryTransport>>>,
    notifications: Arc<Mutex<Vec<String>>>,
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

fn tool_names(harness: &Harness) -> Vec<String> {
    harness
        .session
        .get_all_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

async fn setup<'a>(exposure: impl Into<Option<&'a str>>, options: SetupOptions) -> Mcp {
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let servers: Arc<Mutex<Vec<InMemoryTransport>>> = Arc::default();
    let notifications: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut config = json!({ "url": "http://unused.invalid" });
    if let Some(exposure) = exposure.into() {
        config["exposure"] = json!(exposure);
    }
    if let Some(tool_exposure) = &options.tool_exposure {
        config["toolExposure"] = tool_exposure.clone();
    }
    if let Some(description) = &options.description {
        config["description"] = json!(description);
    }
    let entry = McpServerEntry {
        name: "docs".to_owned(),
        config: validate_mcp_server_config("docs", &config).unwrap(),
        source: "test".to_owned(),
        scope: None,
        override_path: None,
    };
    let fake = FakeOptions {
        list_tools: options.list_tools.clone(),
        resources: options.resources,
        instructions: options.instructions.clone(),
        initialize_delay: Delay::None,
    };
    let mut entries = vec![entry];
    if let Some(name) = options.second_resource_server {
        config["exposure"] = json!("codemode");
        entries.push(McpServerEntry {
            name: name.to_owned(),
            config: validate_mcp_server_config(SLOW_RESOURCE_SERVER, &config).unwrap(),
            ..entries[0].clone()
        });
    }
    let auto = options.auto_enable_codemode;
    let mcp = create_mcp_extension(McpExtensionOptions {
        load_config: Some(Arc::new(move |_ctx| LoadedMcpConfig {
            servers: entries.clone(),
            errors: Vec::new(),
            auto_enable_codemode: auto,
            project_config: None,
        })),
        create_transport: Some({
            let (calls, servers) = (calls.clone(), servers.clone());
            Arc::new(move |entry, _cwd, _auth| {
                let mut fake = fake.clone();
                if options.second_resource_server == Some(entry.name.as_str()) {
                    fake.initialize_delay = Delay::Millis(1_000);
                }
                let transport = create_fake_server(&calls, &fake, &servers);
                async move { Ok(CreatedTransport::new(transport)) }.boxed()
            })
        }),
        ..McpExtensionOptions::default()
    });
    let mut extension_factories = options.extension_factories.clone();
    extension_factories.push(factory({ create_codemode_extension(Default::default()) }));
    if !options.without_tool_search {
        let search = create_tool_search_extension();
        extension_factories.push(factory(search));
    }
    extension_factories.push(factory(mcp));
    let initial = options
        .allowed_tool_names
        .clone()
        .or(options.built_in_tools.clone())
        .unwrap_or_default();
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(initial),
        allowed_tool_names: options.allowed_tool_names.clone(),
        excluded_tool_names: options.excluded_tool_names.clone(),
        session_manager: options.session_manager.clone(),
        extension_factories,
        settings: Some(
            options
                .settings
                .unwrap_or_else(|| settings(json!({"toolMode": "codemode"}))),
        ),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings {
            ui_context: Some(Arc::new(TestUi(notifications.clone()))),
            ..ExtensionBindings::default()
        })
        .await;
    if options.wait_for_tools.unwrap_or(true) {
        wait_for(|| tool_names(&harness).contains(&"mcp__docs__search".to_owned())).await;
    }
    Mcp {
        harness,
        calls,
        servers,
        notifications,
    }
}

fn text(message: &str) -> FauxResponseStep {
    faux_assistant_message(message, FauxAssistantMessageOptions::default()).into()
}

fn tool_use(name: &str, args: Value) -> FauxResponseStep {
    faux_assistant_message(
        vec![faux_tool_call(name, args, None)],
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

fn tool_uses(calls: Vec<(&str, Value)>) -> FauxResponseStep {
    faux_assistant_message(
        calls
            .into_iter()
            .map(|(name, args)| faux_tool_call(name, args, None))
            .collect::<Vec<_>>(),
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

async fn prompt(harness: &Harness, input: &str) {
    harness
        .session
        .prompt(input, PromptOptions::default())
        .await
        .unwrap();
}

fn tool_results(harness: &Harness, name: &str) -> Vec<Arc<ToolResultMessage>> {
    harness
        .session
        .messages()
        .into_iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) if result.tool_name == name => {
                Some(result)
            }
            _ => None,
        })
        .collect()
}

fn tool_result(harness: &Harness, name: &str) -> Arc<ToolResultMessage> {
    tool_results(harness, name)
        .into_iter()
        .next()
        .expect("a tool result")
}

fn result_text(result: &ToolResultMessage) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.clone()),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn system_messages(harness: &Harness) -> Vec<Value> {
    harness
        .session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .filter(|message| message["role"] == "system")
        .collect()
}

fn declared_tool_names(harness: &Harness) -> Vec<String> {
    system_messages(harness)
        .iter()
        .flat_map(|message| {
            message["toolsAdded"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

fn current_declarations(harness: &Harness) -> Vec<String> {
    let messages = harness.session.messages();
    get_current_tools(messages.iter().filter_map(|message| match message {
        AgentMessage::Llm(message) => Some(message),
        _ => None,
    }))
    .iter()
    .map(|tool| tool.name.clone())
    .collect()
}

fn servers_section(harness: &Harness) -> Option<String> {
    let mut section = None;
    for message in system_messages(harness) {
        if let Some(sections) = message["sections"].as_object()
            && let Some(value) = sections.get(MCP_SERVERS_SECTION)
        {
            section = value.as_str().map(str::to_owned);
        }
    }
    section
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn contains_all(actual: &[String], expected: &[&str]) {
    for name in expected {
        assert!(
            actual.iter().any(|candidate| candidate == name),
            "{name} missing from {actual:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_servers_section_uses_bash_only_when_shell_mode_has_the_bridge() {
    let script_section = concat!(
        "MCP servers whose tools are not declared to you. ",
        "Call the tools of `codemode` servers from codemode scripts.\n",
        "- mcp__docs (codemode): Search the docs."
    );
    for (mode, tools, experimental, expected) in [
        (
            "shell",
            &["bash"][..],
            json!({}),
            concat!(
                "MCP servers whose tools are not declared to you. ",
                "Call their tools from bash with the mcp command described in the bash tool.\n",
                "- docs: Search the docs."
            ),
        ),
        (
            "shell",
            &["powershell"],
            json!({}),
            concat!(
                "MCP servers whose tools are not declared to you. ",
                "Call their tools from powershell with the mcp command described in the powershell tool.\n",
                "- docs: Search the docs."
            ),
        ),
        ("shell", &["read"], json!({}), script_section),
        (
            "shell",
            &["bash"],
            json!({"bash": {"commands": false}}),
            script_section,
        ),
        ("codemode", &["codemode"], json!({}), script_section),
        (
            "direct",
            &["bash"],
            json!({"bash": {"commands": true}}),
            script_section,
        ),
    ] {
        let mcp = setup(
            "codemode",
            SetupOptions {
                allowed_tool_names: Some(strings(tools)),
                settings: Some(settings(
                    json!({"toolMode": mode, "experimental": experimental}),
                )),
                description: Some("Search the docs.\nSecond line.".to_owned()),
                ..Default::default()
            },
        )
        .await;
        mcp.harness.set_responses(vec![text("done")]);
        prompt(&mcp.harness, "go").await;
        let expected = format!("<mcp_servers>\n{expected}\n</mcp_servers>");
        assert_eq!(
            servers_section(&mcp.harness).as_deref(),
            Some(expected.as_str()),
            "{mode} {tools:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn bash_commands_keep_tool_guidance_without_repeating_mcp_server_names() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            allowed_tool_names: Some(strings(&["bash"])),
            settings: Some(
                serde_json::from_value(json!({
                    "toolMode": "direct",
                    "experimental": {"bash": {"commands": true}},
                }))
                .unwrap(),
            ),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("done")]);
    prompt(&mcp.harness, "go").await;
    assert_eq!(declared_tool_names(&mcp.harness), ["bash"]);
    let description = system_messages(&mcp.harness)
        .into_iter()
        .flat_map(|message| {
            message["toolsAdded"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find(|tool| tool["name"] == "bash")
        .unwrap()["description"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(description.contains("pixy tool --list"));
    assert!(!description.contains("MCP servers:"));
    assert!(
        !mcp.notifications
            .lock()
            .iter()
            .any(|message| message.contains("neither is active"))
    );
}

#[tokio::test]
async fn keeps_mcp_tools_when_tools_names_no_mcp_tool() {
    for exposure in ["codemode", "deferred"] {
        let mcp = setup(
            exposure,
            SetupOptions {
                allowed_tool_names: Some(strings(&["read", "codemode"])),
                resources: true,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(
            mcp.harness.session.get_active_tool_names(),
            ["read", "codemode"]
        );
        contains_all(
            &mcp.harness.session.get_callable_tool_names(),
            &[
                "mcp__docs__search",
                "mcp__docs__fail",
                "list_mcp_resources",
                "read_mcp_resource",
            ],
        );
        assert!(!tool_names(&mcp.harness).contains(&"bash".to_owned()));
    }
    let mcp = setup(
        "codemode",
        SetupOptions {
            allowed_tool_names: Some(strings(&["codemode"])),
            tool_exposure: Some(json!({ "fail": "direct" })),
            ..Default::default()
        },
    )
    .await;
    wait_for(|| tool_names(&mcp.harness).contains(&"mcp__docs__fail".to_owned())).await;
    assert_eq!(mcp.harness.session.get_active_tool_names(), ["codemode"]);
}

#[tokio::test]
async fn removes_mcp_tools_with_no_tools() {
    let mcp = setup(
        "direct",
        SetupOptions {
            allowed_tool_names: Some(Vec::new()),
            wait_for_tools: Some(false),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("done")]);
    prompt(&mcp.harness, "go").await;
    assert_eq!(mcp.servers.lock().len(), 1);
    assert!(tool_names(&mcp.harness).is_empty());
    assert!(mcp.harness.session.get_active_tool_names().is_empty());
}

#[tokio::test]
async fn lets_tool_search_declare_unnamed_mcp_tools_when_tools_names_it() {
    let mcp = setup(
        "deferred",
        SetupOptions {
            allowed_tool_names: Some(strings(&["tool_search"])),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![
        tool_use(
            "tool_search",
            json!({ "query": "search the docs", "limit": 1 }),
        ),
        text("loaded"),
    ]);
    prompt(&mcp.harness, "load").await;
    assert_eq!(
        mcp.harness.session.get_active_tool_names(),
        ["tool_search", "mcp__docs__search"]
    );
}

#[tokio::test]
async fn mcp_auto_enables_codemode_unless_an_explicit_tools_list_excludes_it() {
    let direct = ["read", "bash", "edit", "write"];
    let environment = SessionEnvironment::new("/", "/", |_| None);
    for (args, config, declared) in [
        (&[][..], json!({"toolMode": "codemode"}), &["codemode"][..]),
        (
            &[][..],
            json!({"toolMode": "codemode", "defaultTools": direct}),
            &["codemode"][..],
        ),
        (
            &[],
            json!({"toolMode": "direct"}),
            &["read", "bash", "edit", "write", "codemode"][..],
        ),
        (
            &["--tools", "read,bash,edit,write"][..],
            json!({"toolMode": "direct"}),
            direct.as_slice(),
        ),
    ] {
        let config = settings(config);
        let selection = resolve_tool_selection(
            &SettingsManager::in_memory(&environment, config.clone(), Default::default()),
            &ToolSelectionOptions {
                tools: parse_args(args).tools,
                ..Default::default()
            },
        )
        .unwrap();
        let mcp = setup(
            None,
            SetupOptions {
                built_in_tools: Some(selection.initial_active_tool_names),
                allowed_tool_names: selection.allowed_tool_names,
                settings: Some(config),
                ..Default::default()
            },
        )
        .await;
        let first_request = Arc::new(Mutex::new(Vec::new()));
        mcp.harness.set_responses(vec![FauxResponseStep::Factory({
            let first_request = first_request.clone();
            Arc::new(move |request| {
                let first_request = first_request.clone();
                async move {
                    *first_request.lock() = get_current_tools(request.context.messages.iter());
                    Ok(faux_assistant_message("ok", Default::default()))
                }
                .boxed()
            })
        })]);
        prompt(&mcp.harness, "first").await;
        let tools = first_request.lock().clone();
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            declared
        );
        if declared.contains(&"read") && declared.contains(&"codemode") {
            let description = &tools
                .iter()
                .find(|tool| tool.name == "codemode")
                .unwrap()
                .description;
            assert!(description.contains("mcp__docs__search"), "{description}");
            assert!(!description.contains("### `read`"), "{description}");
            assert!(
                !description.contains("`tools.read` returns text"),
                "{description}"
            );

            mcp.harness.set_responses(vec![
                tool_use(
                    "codemode",
                    json!({"code": "return await tools.read({path: 'notes.txt'});"}),
                ),
                tool_use(
                    "codemode",
                    json!({"code": r#"
                    const toolsSeen = ALL_TOOLS.map(tool => tool.name);
                    if (toolsSeen.some(name => ["read", "bash", "edit", "write"].includes(name))) {
                        throw new Error("direct tools were exposed to scripts");
                    }
                    return (await tools.mcp__docs__search({query: "pixy"})).structuredContent;
                "#}),
                ),
                text("done"),
            ]);
            prompt(&mcp.harness, "try both routes").await;
            let results = tool_results(&mcp.harness, "codemode");
            assert_eq!(results.len(), 2);
            assert!(results[0].is_error);
            assert!(result_text(&results[0]).contains("tools.read does not exist"));
            assert!(!results[1].is_error, "{}", result_text(&results[1]));
            assert_eq!(*mcp.calls.lock(), [r#"search:{"query":"pixy"}"#]);
        }
    }
}

#[tokio::test]
async fn shell_tool_mode_keeps_mcp_tools_out_of_the_model_loadout() {
    for config in [
        json!({"toolMode": "shell"}),
        json!({"toolMode": "shell", "experimental": {"bash": {"commands": false}}}),
    ] {
        let mcp = setup(
            "codemode",
            SetupOptions {
                built_in_tools: Some(strings(&["bash"])),
                settings: Some(settings(config)),
                tool_exposure: Some(json!({"fail": "direct", "shot": "deferred"})),
                ..Default::default()
            },
        )
        .await;
        mcp.harness.set_responses(vec![text("done")]);
        prompt(&mcp.harness, "go").await;
        assert_eq!(mcp.harness.session.get_active_tool_names(), ["bash"]);
        assert_eq!(mcp.harness.session.get_callable_tool_names(), ["bash"]);
    }
}

#[tokio::test]
async fn filters_mcp_tools_by_the_mcp_entries_of_tools() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            allowed_tool_names: Some(strings(&["codemode", "mcp__docs__s*"])),
            resources: true,
            tool_exposure: Some(json!({ "shot": "direct" })),
            ..Default::default()
        },
    )
    .await;
    wait_for(|| mcp.harness.session.get_active_tool_names() == ["codemode", "mcp__docs__shot"])
        .await;
    let registered = tool_names(&mcp.harness);
    contains_all(&registered, &["mcp__docs__search", "mcp__docs__shot"]);
    assert!(!registered.contains(&"mcp__docs__fail".to_owned()));
    assert!(!registered.contains(&"list_mcp_resources".to_owned()));
}

#[tokio::test]
async fn removes_mcp_tools_matching_exclude_tools_patterns() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            allowed_tool_names: Some(strings(&["codemode"])),
            excluded_tool_names: Some(strings(&["mcp__docs__f*"])),
            ..Default::default()
        },
    )
    .await;
    let registered = tool_names(&mcp.harness);
    assert!(registered.contains(&"mcp__docs__search".to_owned()));
    assert!(!registered.contains(&"mcp__docs__fail".to_owned()));
}

#[tokio::test]
async fn exposes_codemode_only_mcp_tools_through_codemode_and_hides_them_from_the_model() {
    let mcp = setup("codemode", SetupOptions::default()).await;
    let search = create_mcp_tool_name("docs", "search", None);
    mcp.harness.set_responses(vec![
        tool_use(
            "codemode",
            json!({ "code": format!(r#"
                const [a, b] = await Promise.allSettled([
                    tools.{search}({{ query: "mcp" }}),
                    tools.{search}({{ query: "pi" }}),
                ]);
                const failure = await tools.mcp__docs__fail({{}});
                const shot = await tools.mcp__docs__shot({{}});
                image(shot.content[0]);
                text(JSON.stringify({{
                    hits: [...a.value.structuredContent.hits, ...b.value.structuredContent.hits],
                    failed: failure.isError,
                    failure: failure.content[0].text,
                    found: ALL_TOOLS.filter((tool) => tool.name.includes("search")).map((tool) => tool.name),
                }}));
            "#) }),
        ),
        text("done"),
    ]);
    prompt(&mcp.harness, "search the docs").await;

    assert_eq!(mcp.harness.session.get_active_tool_names(), ["codemode"]);
    assert_eq!(declared_tool_names(&mcp.harness), ["codemode"]);
    assert_eq!(
        mcp.harness.session.get_callable_tool_names(),
        [search.as_str(), "mcp__docs__fail", "mcp__docs__shot"]
    );
    let state = mcp.harness.session.state();
    let codemode = state
        .tools
        .iter()
        .find(|tool| tool.declaration().name == "codemode")
        .unwrap();
    let description = codemode.declaration().description.clone();
    assert!(!description.contains("mcp__docs"));
    assert!(!description.contains("Shared MCP Types:"));

    let result = tool_result(&mcp.harness, "codemode");
    assert!(!result.is_error);
    assert_eq!(result.content.len(), 4);
    let InputContent::Text(saved) = &result.content[1] else {
        panic!("expected the saved image label");
    };
    let path = regex::Regex::new(r"^\[Image saved to (\S+\.png) \(image/png, \d+B\)\]$")
        .unwrap()
        .captures(&saved.text)
        .map(|captures| captures[1].to_owned())
        .expect(&saved.text);
    let written = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, written),
        TINY_PNG_BASE64
    );
    let InputContent::Image(image) = &result.content[2] else {
        panic!("expected the image");
    };
    assert_eq!(
        (image.data.as_str(), image.mime_type.as_str()),
        (TINY_PNG_BASE64, "image/png")
    );
    let InputContent::Text(report) = &result.content[3] else {
        panic!("expected the report");
    };
    assert_eq!(
        serde_json::from_str::<Value>(&report.text).unwrap(),
        json!({
            "hits": ["mcp guide", "mcp faq", "pi guide", "pi faq"],
            "failed": true,
            "failure": "server exploded",
            "found": [search],
        })
    );
    assert_eq!(
        *mcp.calls.lock(),
        [
            r#"search:{"query":"mcp"}"#,
            r#"search:{"query":"pi"}"#,
            "fail:{}",
            "shot:{}"
        ]
    );
}

#[tokio::test]
async fn keeps_codemode_only_mcp_tools_callable_across_tree_navigation() {
    let mcp = setup("codemode", SetupOptions::default()).await;
    let search = create_mcp_tool_name("docs", "search", None);
    mcp.harness.set_responses(vec![text("one"), text("two")]);
    prompt(&mcp.harness, "first").await;
    prompt(&mcp.harness, "second").await;
    assert_eq!(mcp.harness.session.get_active_tool_names(), ["codemode"]);
    assert!(
        mcp.harness
            .session
            .get_callable_tool_names()
            .contains(&search)
    );

    let first_assistant = mcp
        .harness
        .session_manager
        .lock()
        .get_entries()
        .into_iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "assistant")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .expect("an assistant entry");
    mcp.harness
        .session
        .navigate_tree(&first_assistant, Default::default())
        .await
        .unwrap();
    assert_eq!(mcp.harness.session.get_active_tool_names(), ["codemode"]);
    assert!(
        mcp.harness
            .session
            .get_callable_tool_names()
            .contains(&search)
    );
}

#[tokio::test]
async fn routes_tools_whose_names_differ_only_in_dash_and_underscore() {
    for reverse in [false, true] {
        let mut extra = vec![
            json!({ "name": "read-file", "description": "dashed", "inputSchema": { "type": "object", "properties": {} } }),
            json!({ "name": "read_file", "description": "underscored", "inputSchema": { "type": "object", "properties": {} } }),
        ];
        if reverse {
            extra.reverse();
        }
        let list: ListTools = Arc::new(move || {
            let mut tools = extra.clone();
            tools.extend(server_tools());
            tools
        });
        let mcp = setup(
            "codemode",
            SetupOptions {
                list_tools: Some(list),
                ..Default::default()
            },
        )
        .await;
        let code = r#"for (const query of ["dashed", "underscored"]) await tools[(await searchTools(query))[0].name]({});"#;
        mcp.harness.set_responses(vec![
            tool_use("codemode", json!({ "code": code })),
            text("done"),
        ]);
        prompt(&mcp.harness, "go").await;
        assert_eq!(*mcp.calls.lock(), ["read-file:{}", "read_file:{}"]);
    }
}

fn connection_wait_event(name: &str) -> ToolCallEvent {
    ToolCallEvent {
        call: ToolInvocation {
            tool_call_id: "connection-wait".to_owned(),
            tool_name: name.to_owned(),
            parent_tool_call_id: None,
        },
        input: Default::default(),
    }
}

#[tokio::test(start_paused = true)]
async fn waits_for_the_registered_mcp_server_when_the_name_and_label_point_elsewhere() {
    let server = "docs/_";
    let mut initial_tools = server_tools();
    initial_tools.push(json!({ "name": "_/search", "inputSchema": { "type": "object" } }));
    let tools = Arc::new(Mutex::new(initial_tools));
    let mcp = setup(
        "direct",
        SetupOptions {
            second_resource_server: Some(server),
            list_tools: Some({
                let tools = tools.clone();
                Arc::new(move || tools.lock().clone())
            }),
            ..Default::default()
        },
    )
    .await;
    let runner = mcp.harness.session.extension_runner();
    let name = create_mcp_tool_name(server, "search", Some(&|_| true));
    wait_for(|| runner.get_tool_definition(&name).is_some()).await;
    let registered = runner.get_tool_definition(&name).unwrap();
    let decoy_name = create_mcp_tool_name(server, "search", None);
    let decoy = runner.get_tool_definition(&decoy_name).unwrap();
    assert_eq!(registered.label, decoy.label);
    assert_eq!(
        registered.mcp_identity(),
        Some(&McpToolIdentity::Tool {
            server: server.to_owned(),
            tool: "search".to_owned(),
        }),
    );
    assert_eq!(
        decoy.mcp_identity(),
        Some(&McpToolIdentity::Tool {
            server: "docs".to_owned(),
            tool: "_/search".to_owned(),
        }),
    );

    tools
        .lock()
        .push(json!({ "name": "ready", "inputSchema": { "type": "object" } }));
    let slow_tool = create_mcp_tool_name(server, "ready", None);
    let command = runner.get_command("mcp").unwrap();
    let mut reconnecting = (command.command.options.handler)((
        format!("reconnect {server}"),
        runner.create_command_context(),
    ));
    assert!(futures::poll!(&mut reconnecting).is_pending());
    assert!(runner.get_tool_definition(&slow_tool).is_none());

    let mut event = connection_wait_event(&name);
    let mut waiting = pin!(runner.emit_tool_call(&mut event));
    assert!(futures::poll!(&mut waiting).is_pending());
    waiting.await.unwrap();
    assert!(runner.get_tool_definition(&slow_tool).is_some());
    reconnecting.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn does_not_wait_for_mcp_when_an_ordinary_extension_supplies_the_definition() {
    let name = "mcp__docs__read_file_d7d89111";
    let replacement = factory(move |api| {
        let mut definition = create_mcp_tool_definition(McpToolDefinitionOptions {
            server: SLOW_RESOURCE_SERVER.to_owned(),
            tool: serde_json::from_value(server_tools().remove(0)).unwrap(),
            name: name.to_owned(),
            exposure: McpExposure::Direct,
            namespace: ToolNamespace {
                name: "mcp__slow".to_owned(),
                aliases: vec![SLOW_RESOURCE_SERVER.to_owned()],
                description: None,
                instructions: None,
            },
            timeout_ms: 1_000,
            get_client: Arc::new(|| async { Err("unused".to_owned()) }.boxed()),
            readable_resources: Arc::new(|| false),
        });
        definition.label = "docs/read-file".to_owned();
        api.register_tool(definition)
    });
    let mcp = setup(
        "direct",
        SetupOptions {
            second_resource_server: Some(SLOW_RESOURCE_SERVER),
            list_tools: Some(Arc::new(|| {
                let mut tools = server_tools();
                for name in ["read-file", "read_file"] {
                    tools.push(json!({
                        "name": name,
                        "inputSchema": { "type": "object" },
                    }));
                }
                tools
            })),
            extension_factories: vec![replacement],
            ..Default::default()
        },
    )
    .await;
    let runner = mcp.harness.session.extension_runner();
    let registered = runner.get_tool_definition(name).unwrap();
    assert_eq!(registered.label, "docs/read-file");
    assert_eq!(registered.mcp_identity(), None);
    assert_eq!(
        runner
            .get_tool_definition("mcp__docs__read_file_89d3d850")
            .unwrap()
            .mcp_identity(),
        Some(&McpToolIdentity::Tool {
            server: "docs".to_owned(),
            tool: "read_file".to_owned(),
        }),
    );
    let slow_tool = "mcp__slow__search";
    assert!(runner.get_tool_definition(slow_tool).is_none());

    let mut event = connection_wait_event(name);
    let mut waiting = pin!(runner.emit_tool_call(&mut event));
    assert!(futures::poll!(&mut waiting).is_ready());
    assert!(runner.get_tool_definition(slow_tool).is_none());
}

#[tokio::test(start_paused = true)]
async fn does_not_wait_for_mcp_for_an_ordinary_tool_with_a_resource_tool_name() {
    let name = "list_mcp_resources";
    let ordinary = factory(move |api| {
        api.register_tool(text_tool(name, |_| async { Ok(text_result("ok")) }.boxed()))
    });
    let mcp = setup(
        "direct",
        SetupOptions {
            second_resource_server: Some(SLOW_RESOURCE_SERVER),
            extension_factories: vec![ordinary],
            ..Default::default()
        },
    )
    .await;
    let runner = mcp.harness.session.extension_runner();
    assert_eq!(
        runner.get_tool_definition(name).unwrap().mcp_identity(),
        None
    );
    assert!(runner.get_tool_definition("mcp__slow__search").is_none());

    let mut event = connection_wait_event(name);
    let mut waiting = pin!(runner.emit_tool_call(&mut event));
    assert!(futures::poll!(&mut waiting).is_ready());
}

#[tokio::test]
async fn rejects_direct_model_calls_to_codemode_only_mcp_tools() {
    let mcp = setup("codemode", SetupOptions::default()).await;
    mcp.harness.set_responses(vec![
        tool_use("mcp__docs__search", json!({ "query": "x" })),
        text("done"),
    ]);
    prompt(&mcp.harness, "go").await;
    let result = tool_result(&mcp.harness, "mcp__docs__search");
    assert!(result.is_error);
    assert_eq!(result_text(&result), "Tool mcp__docs__search not found");
    assert!(mcp.calls.lock().is_empty());
}

#[tokio::test]
async fn declares_directly_exposed_mcp_tools_to_the_model() {
    let mcp = setup("direct", SetupOptions::default()).await;
    mcp.harness.set_responses(vec![
        tool_use("mcp__docs__search", json!({ "query": "direct" })),
        text("done"),
    ]);
    prompt(&mcp.harness, "go").await;
    assert_eq!(
        declared_tool_names(&mcp.harness),
        ["mcp__docs__search", "mcp__docs__fail", "mcp__docs__shot"]
    );
    assert!(
        !mcp.harness
            .session
            .get_active_tool_names()
            .contains(&"codemode".to_owned())
    );
    let result = tool_result(&mcp.harness, "mcp__docs__search");
    assert_eq!(result_text(&result), "direct guide\ndirect faq");
}

#[tokio::test]
async fn withdraws_and_restores_mcp_tools_the_server_changes() {
    for exposure in ["direct", "codemode"] {
        let current: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(server_tools()));
        let list: ListTools = {
            let current = current.clone();
            Arc::new(move || current.lock().clone())
        };
        let mcp = setup(
            exposure,
            SetupOptions {
                list_tools: Some(list),
                ..Default::default()
            },
        )
        .await;
        mcp.harness.set_responses(vec![text("ready")]);
        prompt(&mcp.harness, "start").await;
        let reachable = |mcp: &Mcp| {
            if exposure == "direct" {
                mcp.harness.session.get_active_tool_names()
            } else {
                mcp.harness.session.get_callable_tool_names()
            }
        };
        let list_changed = |mcp: &Mcp| {
            let server = mcp.servers.lock().last().cloned().unwrap();
            async move {
                server
                    .send(
                        JsonRpcMessage::notification("notifications/tools/list_changed", None),
                        McpTransportSendOptions::default(),
                    )
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        assert!(reachable(&mcp).contains(&"mcp__docs__fail".to_owned()));

        *current.lock() = server_tools()
            .into_iter()
            .filter(|tool| tool["name"] != "fail")
            .collect();
        list_changed(&mcp).await;
        wait_for(|| !reachable(&mcp).contains(&"mcp__docs__fail".to_owned())).await;
        assert!(reachable(&mcp).contains(&"mcp__docs__search".to_owned()));

        *current.lock() = server_tools();
        list_changed(&mcp).await;
        wait_for(|| reachable(&mcp).contains(&"mcp__docs__fail".to_owned())).await;
    }
}

#[tokio::test]
async fn lists_and_reads_resources_with_codex_s_resource_tools() {
    let mcp = setup(
        "direct",
        SetupOptions {
            resources: true,
            ..Default::default()
        },
    )
    .await;
    let runner = mcp.harness.session.extension_runner();
    for name in [
        "list_mcp_resources",
        "list_mcp_resource_templates",
        "read_mcp_resource",
    ] {
        assert_eq!(
            runner.get_tool_definition(name).unwrap().mcp_identity(),
            Some(&McpToolIdentity::Resource {
                server_argument: "server",
            }),
        );
    }
    mcp.harness.set_responses(vec![
        tool_uses(vec![
            ("list_mcp_resources", json!({})),
            ("list_mcp_resource_templates", json!({ "server": "docs" })),
            (
                "read_mcp_resource",
                json!({ "server": "docs", "uri": "docs://pages/setup" }),
            ),
        ]),
        tool_use(
            "read_mcp_resource",
            json!({ "server": "nope", "uri": "docs://x" }),
        ),
        text("done"),
    ]);
    prompt(&mcp.harness, "read").await;

    contains_all(
        &mcp.harness.session.get_active_tool_names(),
        &[
            "list_mcp_resources",
            "list_mcp_resource_templates",
            "read_mcp_resource",
        ],
    );
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&tool_result(
            &mcp.harness,
            "list_mcp_resources"
        )))
        .unwrap(),
        json!({ "resources": [{ "server": "docs", "uri": "docs://intro", "name": "intro", "mimeType": "text/markdown" }] })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&tool_result(
            &mcp.harness,
            "list_mcp_resource_templates"
        )))
        .unwrap(),
        json!({ "server": "docs", "resourceTemplates": [{ "server": "docs", "uriTemplate": "docs://pages/{slug}", "name": "page" }] })
    );
    let results = tool_results(&mcp.harness, "read_mcp_resource");
    assert_eq!(result_text(&results[0]), "# docs://pages/setup");
    assert!(results[1].is_error);
    assert_eq!(
        result_text(&results[1]),
        "MCP server \"nope\" has no resources. Servers with resources: docs"
    );
    assert_eq!(*mcp.calls.lock(), ["read:docs://pages/setup"]);
}

#[tokio::test(start_paused = true)]
async fn resource_calls_wait_for_all_ready_servers_even_when_targeted() {
    let slow_tool = create_mcp_tool_name(SLOW_RESOURCE_SERVER, "search", None);
    for (tool, args, expected, is_error) in [
        (
            "read_mcp_resource",
            json!({ "server": " docs ", "uri": "docs://intro" }),
            "# docs://intro",
            false,
        ),
        (
            "list_mcp_resource_templates",
            json!({ "server": "docs" }),
            r#"{"server":"docs","resourceTemplates":[{"server":"docs","uriTemplate":"docs://pages/{slug}","name":"page"}]}"#,
            false,
        ),
        (
            "list_mcp_resources",
            json!({ "server": "docs" }),
            r#"{"server":"docs","resources":[{"server":"docs","uri":"docs://intro","name":"intro","mimeType":"text/markdown"}]}"#,
            false,
        ),
        (
            "list_mcp_resources",
            json!({ "server": "slow" }),
            r#"{"server":"slow","resources":[{"server":"slow","uri":"docs://intro","name":"intro","mimeType":"text/markdown"}]}"#,
            false,
        ),
        (
            "list_mcp_resources",
            json!({}),
            r#"{"resources":[{"server":"docs","uri":"docs://intro","name":"intro","mimeType":"text/markdown"},{"server":"slow","uri":"docs://intro","name":"intro","mimeType":"text/markdown"}]}"#,
            false,
        ),
        (
            "list_mcp_resources",
            json!({ "server": "missing" }),
            r#"MCP server "missing" has no resources. Servers with resources: docs, slow"#,
            true,
        ),
    ] {
        let mcp = setup(
            "direct",
            SetupOptions {
                resources: true,
                second_resource_server: Some(SLOW_RESOURCE_SERVER),
                ..Default::default()
            },
        )
        .await;
        assert!(!tool_names(&mcp.harness).contains(&slow_tool), "{tool}");
        mcp.harness
            .set_responses(vec![tool_use(tool, args), text("done")]);
        prompt(&mcp.harness, "use resources").await;
        let result = tool_result(&mcp.harness, tool);
        assert_eq!(result.is_error, is_error, "{tool}");
        assert_eq!(result_text(&result), expected, "{tool}");
        assert!(tool_names(&mcp.harness).contains(&slow_tool), "{tool}");
    }
}

#[tokio::test]
async fn makes_the_resource_tools_callable_from_codemode_for_codemode_servers() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            resources: true,
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![
        tool_use(
            "codemode",
            json!({ "code": r#"const listed = await tools.list_mcp_resources({ server: "docs" });
const read = await tools.read_mcp_resource({ server: "docs", uri: listed.resources[0].uri });
return { uris: listed.resources.map((r) => r.uri), text: read.contents[0].text };"# }),
        ),
        text("done"),
    ]);
    prompt(&mcp.harness, "read").await;
    assert_eq!(mcp.harness.session.get_active_tool_names(), ["codemode"]);
    let output = result_text(&tool_result(&mcp.harness, "codemode"));
    let last = output.split('\n').next_back().unwrap_or_default();
    assert_eq!(
        serde_json::from_str::<Value>(last).unwrap(),
        json!({ "uris": ["docs://intro"], "text": "# docs://intro" })
    );
    assert_eq!(*mcp.calls.lock(), ["read:docs://intro"]);
}

#[tokio::test]
async fn applies_per_tool_exposure_overrides() {
    let mcp = setup(
        "hidden",
        SetupOptions {
            tool_exposure: Some(json!({ "search": "direct", "s*": "codemode" })),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("ready")]);
    prompt(&mcp.harness, "start").await;
    assert_eq!(
        declared_tool_names(&mcp.harness),
        ["codemode", "mcp__docs__search"]
    );
    assert_eq!(
        mcp.harness.session.get_callable_tool_names(),
        ["mcp__docs__search", "mcp__docs__shot"]
    );
    let state = mcp.harness.session.state();
    let description = state
        .tools
        .iter()
        .find(|tool| tool.declaration().name == "codemode")
        .map(|tool| tool.declaration().description.clone())
        .unwrap();
    assert!(!description.contains("mcp__docs__shot"));
    assert!(!description.contains("mcp__docs__fail"));
}

#[tokio::test]
async fn describes_the_server_with_its_configured_description_and_returns_its_instructions_to_scripts()
 {
    let mcp = setup(
        "codemode",
        SetupOptions {
            description: Some("Search the product docs".to_owned()),
            instructions: Some("Always search before reading.".to_owned()),
            built_in_tools: Some(strings(&["tool_search"])),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![
        tool_use(
            "codemode",
            json!({ "code": r#"const docs = await describeNamespace("mcp__docs");
const aliases = await Promise.all(["docs", "mcp__docs"].map((name) => describeNamespace(name)));
return { docs, sameForAliases: aliases.every((alias) => JSON.stringify(alias) === JSON.stringify(docs)), none: await describeNamespace("mcp__nope") };"# }),
        ),
        text("done"),
    ]);
    prompt(&mcp.harness, "go").await;
    let state = mcp.harness.session.state();
    for name in ["codemode", "tool_search"] {
        let description = state
            .tools
            .iter()
            .find(|tool| tool.declaration().name == name)
            .map(|tool| tool.declaration().description.clone())
            .unwrap_or_default();
        assert!(!description.contains("Always search"));
        if name == "codemode" {
            assert!(!description.contains("mcp__docs"));
        }
    }
    let output = result_text(&tool_result(&mcp.harness, "codemode"));
    let last = output.split('\n').next_back().unwrap_or_default();
    assert_eq!(
        serde_json::from_str::<Value>(last).unwrap(),
        json!({
            "docs": {
                "name": "mcp__docs",
                "description": "Search the product docs",
                "instructions": "Always search before reading.",
                "tools": ["mcp__docs__search", "mcp__docs__fail", "mcp__docs__shot"],
            },
            "sameForAliases": true,
        })
    );
    assert!(
        servers_section(&mcp.harness)
            .unwrap()
            .contains("- mcp__docs (codemode): Search the product docs")
    );
}

#[tokio::test]
async fn lists_servers_by_the_first_line_of_their_instructions_without_a_configured_description() {
    let mcp = setup(
        "deferred",
        SetupOptions {
            instructions: Some("Docs search.\nLong guidance.".to_owned()),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("done")]);
    prompt(&mcp.harness, "go").await;
    let section = servers_section(&mcp.harness).unwrap();
    assert!(
        section.contains("- mcp__docs (tool_search): Docs search.\n"),
        "{section}"
    );
    assert!(!section.contains("Long guidance"));
}

#[tokio::test]
async fn does_not_activate_codemode_when_auto_enable_codemode_is_false() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            auto_enable_codemode: Some(false),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("ready")]);
    prompt(&mcp.harness, "start").await;
    assert!(mcp.harness.session.get_active_tool_names().is_empty());
    assert!(
        mcp.harness
            .session
            .get_callable_tool_names()
            .contains(&"mcp__docs__search".to_owned())
    );
    assert_eq!(
        *mcp.notifications.lock(),
        [
            "MCP tools are only reachable from the codemode or tool_search tool, but neither is active (autoEnableCodemode is false); they cannot be called."
        ]
    );
}

#[tokio::test]
async fn treats_codemode_mcp_tools_as_reachable_through_an_active_tool_search() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            auto_enable_codemode: Some(false),
            built_in_tools: Some(strings(&["tool_search"])),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![
        tool_use(
            "tool_search",
            json!({ "query": "search the docs", "limit": 1 }),
        ),
        tool_use("mcp__docs__search", json!({ "query": "loaded" })),
        text("done"),
    ]);
    prompt(&mcp.harness, "go").await;
    assert_eq!(
        mcp.harness.session.get_active_tool_names(),
        ["tool_search", "mcp__docs__search"]
    );
    assert_eq!(
        result_text(&tool_result(&mcp.harness, "mcp__docs__search")),
        "loaded guide\nloaded faq"
    );
    assert!(mcp.notifications.lock().is_empty());
}

#[tokio::test]
async fn reaches_deferred_mcp_tools_through_codemode_when_tool_search_is_not_available() {
    let mcp = setup(
        "deferred",
        SetupOptions {
            built_in_tools: Some(strings(&["codemode"])),
            without_tool_search: true,
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("ready")]);
    prompt(&mcp.harness, "start").await;
    assert_eq!(mcp.harness.session.get_active_tool_names(), ["codemode"]);
    assert!(
        mcp.harness
            .session
            .get_callable_tool_names()
            .contains(&"mcp__docs__search".to_owned())
    );
    assert!(mcp.notifications.lock().is_empty());
}

#[tokio::test]
async fn warns_when_deferred_mcp_tools_have_neither_tool_search_nor_codemode() {
    let mcp = setup(
        "deferred",
        SetupOptions {
            without_tool_search: true,
            allowed_tool_names: None,
            built_in_tools: None,
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("ready")]);
    prompt(&mcp.harness, "start").await;
    assert!(mcp.harness.session.get_active_tool_names().is_empty());
    assert_eq!(
        *mcp.notifications.lock(),
        [
            "MCP tools are only reachable from the codemode or tool_search tool, but neither is active; they cannot be called."
        ]
    );
}

struct Slow {
    harness: Harness,
    calls: Arc<Mutex<Vec<String>>>,
    notifications: Arc<Mutex<Vec<String>>>,
}

struct SlowConfig {
    exposure: Option<&'static str>,
    tool_exposure: Option<Value>,
    name: &'static str,
    instructions: Option<&'static str>,
}

impl Default for SlowConfig {
    fn default() -> Self {
        Self {
            exposure: None,
            tool_exposure: None,
            name: "slow",
            instructions: None,
        }
    }
}

async fn setup_slow(config: SlowConfig, delay: Delay, startup_wait_ms: Option<u64>) -> Slow {
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let notifications: Arc<Mutex<Vec<String>>> = Arc::default();
    let servers: Arc<Mutex<Vec<InMemoryTransport>>> = Arc::default();
    let mut raw = json!({ "url": "http://unused.invalid" });
    if let Some(exposure) = config.exposure {
        raw["exposure"] = json!(exposure);
    }
    if let Some(tool_exposure) = config.tool_exposure {
        raw["toolExposure"] = tool_exposure;
    }
    let entry = McpServerEntry {
        name: config.name.to_owned(),
        config: validate_mcp_server_config(config.name, &raw).unwrap(),
        source: "test".to_owned(),
        scope: None,
        override_path: None,
    };
    let fake = FakeOptions {
        instructions: config.instructions.map(str::to_owned),
        initialize_delay: delay,
        ..FakeOptions::default()
    };
    let mcp = create_mcp_extension(McpExtensionOptions {
        load_config: Some(Arc::new(move |_ctx| LoadedMcpConfig {
            servers: vec![entry.clone()],
            errors: Vec::new(),
            auto_enable_codemode: None,
            project_config: None,
        })),
        create_transport: Some({
            let (calls, servers) = (calls.clone(), servers.clone());
            Arc::new(move |_entry, _cwd, _auth| {
                let transport = create_fake_server(&calls, &fake, &servers);
                async move { Ok(CreatedTransport::new(transport)) }.boxed()
            })
        }),
        startup_wait_ms,
        ..McpExtensionOptions::default()
    });
    let codemode = create_codemode_extension(Default::default());
    let search = create_tool_search_extension();
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(Vec::new()),
        extension_factories: vec![factory(codemode), factory(search), factory(mcp)],
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings {
            ui_context: Some(Arc::new(TestUi(notifications.clone()))),
            ..ExtensionBindings::default()
        })
        .await;
    Slow {
        harness,
        calls,
        notifications,
    }
}

fn assistant_texts(harness: &Harness) -> Vec<String> {
    harness
        .session
        .messages()
        .into_iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(Message::Assistant(assistant)) => Some(
                assistant
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        pixy_ai::types::AssistantContent::Text(text) => Some(text.text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(""),
            ),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn does_not_hold_the_first_prompt_for_codemode_servers_that_are_still_connecting() {
    let slow = setup_slow(SlowConfig::default(), Delay::Never, None).await;
    slow.harness.set_responses(vec![text("ready")]);
    prompt(&slow.harness, "start").await;
    assert_eq!(assistant_texts(&slow.harness), ["ready"]);
    assert_eq!(declared_tool_names(&slow.harness), ["codemode"]);
}

#[tokio::test]
async fn keeps_the_codemode_description_unchanged_when_the_server_connects() {
    let slow = setup_slow(SlowConfig::default(), Delay::Millis(20), None).await;
    let description = |harness: &Harness| {
        harness
            .session
            .state()
            .tools
            .iter()
            .find(|tool| tool.declaration().name == "codemode")
            .map(|tool| tool.declaration().description.clone())
    };
    let before = description(&slow.harness);
    assert!(before.is_some());
    wait_for(|| {
        slow.harness
            .session
            .get_callable_tool_names()
            .contains(&"mcp__slow__search".to_owned())
    })
    .await;
    assert_eq!(description(&slow.harness), before);
}

#[tokio::test]
async fn lists_a_server_before_it_connects_and_appends_its_summary_with_the_next_prompt() {
    let slow = setup_slow(
        SlowConfig {
            instructions: Some("Slow docs.\nMore."),
            ..SlowConfig::default()
        },
        Delay::Millis(30),
        None,
    )
    .await;
    slow.harness.set_responses(vec![text("one"), text("two")]);
    prompt(&slow.harness, "first").await;
    wait_for(|| {
        slow.harness
            .session
            .get_callable_tool_names()
            .contains(&"mcp__slow__search".to_owned())
    })
    .await;
    prompt(&slow.harness, "second").await;

    let messages = system_messages(&slow.harness);
    assert_eq!(messages.len(), 2);
    assert!(
        messages[0]["sections"][MCP_SERVERS_SECTION]
            .as_str()
            .unwrap()
            .contains("- mcp__slow (codemode)\n")
    );
    let patch = messages[1]["sections"].as_object().unwrap();
    assert_eq!(patch.len(), 1);
    assert!(
        patch[MCP_SERVERS_SECTION]
            .as_str()
            .unwrap()
            .contains("- mcp__slow (codemode): Slow docs.")
    );
}

#[tokio::test]
async fn waits_for_servers_with_direct_tools_before_listing_the_servers() {
    let slow = setup_slow(
        SlowConfig {
            exposure: Some("direct"),
            tool_exposure: Some(json!({ "shot": "codemode" })),
            instructions: Some("Slow docs."),
            ..SlowConfig::default()
        },
        Delay::Millis(30),
        None,
    )
    .await;
    slow.harness.set_responses(vec![text("ready")]);
    prompt(&slow.harness, "start").await;
    assert!(
        servers_section(&slow.harness)
            .unwrap()
            .contains("- mcp__slow (codemode): Slow docs.")
    );
}

#[tokio::test]
async fn leaves_servers_with_only_direct_tools_out_of_the_servers_section() {
    let slow = setup_slow(
        SlowConfig {
            exposure: Some("direct"),
            ..SlowConfig::default()
        },
        Delay::None,
        None,
    )
    .await;
    slow.harness.set_responses(vec![text("ready")]);
    prompt(&slow.harness, "start").await;
    assert_eq!(servers_section(&slow.harness), None);
}

#[tokio::test]
async fn waits_for_the_servers_a_codemode_script_names() {
    let slow = setup_slow(SlowConfig::default(), Delay::Millis(30), None).await;
    slow.harness.set_responses(vec![
        tool_use(
            "codemode",
            json!({ "code": r#"return (await tools.mcp__slow__search({ query: "q" })).structuredContent;"# }),
        ),
        text("done"),
    ]);
    prompt(&slow.harness, "go").await;
    let result = tool_result(&slow.harness, "codemode");
    assert!(!result.is_error);
    let output = result_text(&result);
    assert_eq!(
        serde_json::from_str::<Value>(output.split('\n').next_back().unwrap()).unwrap(),
        json!({ "hits": ["q guide", "q faq"] })
    );
    assert_eq!(*slow.calls.lock(), [r#"search:{"query":"q"}"#]);
}

#[tokio::test]
async fn waits_for_servers_whose_script_identifiers_differ_from_their_names() {
    let slow = setup_slow(
        SlowConfig {
            name: "slow-docs",
            ..SlowConfig::default()
        },
        Delay::Millis(30),
        None,
    )
    .await;
    slow.harness.set_responses(vec![
        tool_use(
            "codemode",
            json!({ "code": r#"await tools.mcp__slow_docs__search({ query: "q" });
const names = ["slow-docs", "slow_docs", "mcp__slow-docs", "mcp__slow_docs"];
return [...new Set(await Promise.all(names.map(async (name) => (await describeNamespace(name))?.name)))];"# }),
        ),
        text("done"),
    ]);
    prompt(&slow.harness, "go").await;
    let result = tool_result(&slow.harness, "codemode");
    assert!(!result.is_error);
    assert_eq!(
        result_text(&result).split('\n').next_back().unwrap(),
        r#"["mcp__slow_docs"]"#
    );
    assert_eq!(*slow.calls.lock(), [r#"search:{"query":"q"}"#]);
}

#[tokio::test]
async fn does_not_wait_for_servers_a_codemode_script_does_not_name() {
    let slow = setup_slow(SlowConfig::default(), Delay::Never, None).await;
    slow.harness.set_responses(vec![
        tool_use("codemode", json!({ "code": "return 1 + 1;" })),
        text("done"),
    ]);
    prompt(&slow.harness, "go").await;
    assert_eq!(
        result_text(&tool_result(&slow.harness, "codemode"))
            .split('\n')
            .next_back()
            .unwrap(),
        "2"
    );
}

#[tokio::test]
async fn waits_for_servers_before_tool_search_searches() {
    let slow = setup_slow(
        SlowConfig {
            exposure: Some("deferred"),
            ..SlowConfig::default()
        },
        Delay::Millis(30),
        None,
    )
    .await;
    slow.harness.set_responses(vec![
        tool_use(
            "tool_search",
            json!({ "query": "search the docs", "limit": 1 }),
        ),
        tool_use("mcp__slow__search", json!({ "query": "late" })),
        text("done"),
    ]);
    prompt(&slow.harness, "go").await;
    assert_eq!(
        result_text(&tool_result(&slow.harness, "mcp__slow__search")),
        "late guide\nlate faq"
    );
}

#[tokio::test]
async fn holds_the_first_prompt_for_servers_with_direct_tools() {
    let slow = setup_slow(
        SlowConfig {
            exposure: Some("direct"),
            ..SlowConfig::default()
        },
        Delay::Millis(30),
        None,
    )
    .await;
    slow.harness.set_responses(vec![text("ready")]);
    prompt(&slow.harness, "start").await;
    assert!(declared_tool_names(&slow.harness).contains(&"mcp__slow__search".to_owned()));
}

#[tokio::test]
async fn holds_the_first_prompt_for_servers_with_direct_tools_only_up_to_startup_wait_ms() {
    let slow = setup_slow(
        SlowConfig {
            exposure: Some("direct"),
            ..SlowConfig::default()
        },
        Delay::Never,
        Some(20),
    )
    .await;
    slow.harness.set_responses(vec![text("ready")]);
    prompt(&slow.harness, "start").await;
    assert_eq!(assistant_texts(&slow.harness), ["ready"]);
    assert!(slow.harness.session.get_active_tool_names().is_empty());
    assert_eq!(
        *slow.notifications.lock(),
        ["MCP servers are still connecting; their tools become available once connected."]
    );
}

#[tokio::test]
async fn does_not_let_codemode_call_itself_or_inactive_direct_tools() {
    let mcp = setup("direct", SetupOptions::default()).await;
    mcp.harness.set_responses(vec![text("ready")]);
    prompt(&mcp.harness, "start").await;
    mcp.harness
        .session
        .set_active_tools_by_name(&["codemode".to_owned(), "mcp__docs__search".to_owned()]);
    assert_eq!(
        mcp.harness.session.get_callable_tool_names(),
        ["mcp__docs__search"]
    );
}

#[tokio::test]
async fn finds_tools_from_scripts_with_search_tools_and_describe_tool() {
    let mcp = setup("codemode", SetupOptions::default()).await;
    mcp.harness.set_responses(vec![
        tool_use(
            "codemode",
            json!({ "code": r#"
                const [match] = await searchTools("search the docs", { limit: 1 });
                const none = await searchTools("docs", { namespace: "mcp__other" });
                const declaration = await describeTool(match.name);
                const result = await tools[match.name]({ query: "found" });
                text(JSON.stringify({
                    name: match.name,
                    sameAsAllTools: ALL_TOOLS.find((tool) => tool.name === match.name).description === match.description,
                    none: none.length,
                    declared: declaration.includes("codemode tool declaration:"),
                    missing: (await describeTool("nope")) === undefined,
                    hits: result.structuredContent.hits,
                }));
            "# }),
        ),
        text("done"),
    ]);
    prompt(&mcp.harness, "go").await;
    let result = tool_result(&mcp.harness, "codemode");
    assert!(!result.is_error);
    let InputContent::Text(report) = &result.content[1] else {
        panic!("expected the report");
    };
    assert_eq!(
        serde_json::from_str::<Value>(&report.text).unwrap(),
        json!({
            "name": "mcp__docs__search",
            "sameAsAllTools": true,
            "none": 0,
            "declared": true,
            "missing": true,
            "hits": ["found guide", "found faq"],
        })
    );
    assert_eq!(*mcp.calls.lock(), [r#"search:{"query":"found"}"#]);
}

#[tokio::test]
async fn finds_nothing_to_load_when_every_matching_tool_is_already_declared() {
    let mcp = setup(
        "direct",
        SetupOptions {
            built_in_tools: Some(strings(&["tool_search"])),
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![
        tool_use("tool_search", json!({ "query": "docs" })),
        text("done"),
    ]);
    prompt(&mcp.harness, "go").await;
    assert_eq!(
        result_text(&tool_result(&mcp.harness, "tool_search")),
        "No matching tools found."
    );
}

#[tokio::test]
async fn activates_tool_search_for_deferred_mcp_tools_and_keeps_loaded_tools_declared_on_the_branch()
 {
    let mcp = setup("deferred", SetupOptions::default()).await;
    let search = create_mcp_tool_name("docs", "search", None);
    mcp.harness.set_responses(vec![
        tool_use(
            "tool_search",
            json!({ "query": "search the docs", "limit": 1 }),
        ),
        tool_use(&search, json!({ "query": "loaded" })),
        text("done"),
    ]);
    prompt(&mcp.harness, "find a docs tool").await;
    assert_eq!(
        mcp.harness.session.get_active_tool_names(),
        ["tool_search".to_owned(), search.clone()]
    );
    assert_eq!(
        result_text(&tool_result(&mcp.harness, "tool_search")),
        format!(
            "Loaded 1 tool. They are available from your next call:\n- {search}: Search the docs."
        )
    );
    let loaded: Vec<Value> = system_messages(&mcp.harness)
        .into_iter()
        .filter(|message| {
            message["toolsAdded"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == search.as_str()))
        })
        .collect();
    assert_eq!(loaded.len(), 1);
    let added: Vec<&str> = loaded[0]["toolsAdded"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(added, [search.as_str()]);
    assert_eq!(
        result_text(&tool_result(&mcp.harness, &search)),
        "loaded guide\nloaded faq"
    );
    assert_eq!(*mcp.calls.lock(), [r#"search:{"query":"loaded"}"#]);

    let branch = mcp.harness.session_manager.lock().get_entries();
    let first_user = branch
        .iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .unwrap();
    let last = branch
        .last()
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .unwrap();
    mcp.harness
        .session
        .navigate_tree(&first_user, Default::default())
        .await
        .unwrap();
    assert!(
        !mcp.harness
            .session
            .get_active_tool_names()
            .contains(&search)
    );
    mcp.harness
        .session
        .navigate_tree(&last, Default::default())
        .await
        .unwrap();
    assert!(
        mcp.harness
            .session
            .get_active_tool_names()
            .contains(&search)
    );
}

struct Plugins {
    harness: Harness,
    connected: Arc<Mutex<Vec<McpServerEntry>>>,
}

async fn setup_plugins(
    plugins: Vec<crate::session_support::Factory>,
    configured: Vec<McpServerEntry>,
) -> Plugins {
    let connected: Arc<Mutex<Vec<McpServerEntry>>> = Arc::default();
    let servers: Arc<Mutex<Vec<InMemoryTransport>>> = Arc::default();
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = connected.clone();
    let mcp = create_mcp_extension(McpExtensionOptions {
        load_config: Some(Arc::new(move |_ctx| LoadedMcpConfig {
            servers: configured.clone(),
            errors: Vec::new(),
            auto_enable_codemode: None,
            project_config: None,
        })),
        create_transport: Some(Arc::new(move |entry, _cwd, _auth| {
            record.lock().push(entry);
            let transport = create_fake_server(&calls, &FakeOptions::default(), &servers);
            async move { Ok(CreatedTransport::new(transport)) }.boxed()
        })),
        ..McpExtensionOptions::default()
    });
    let codemode = create_codemode_extension(Default::default());
    let mut extension_factories = plugins;
    extension_factories.push(factory(codemode));
    extension_factories.push(factory(mcp));
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(Vec::new()),
        extension_factories,
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    Plugins { harness, connected }
}

#[tokio::test]
async fn connects_servers_registered_while_extensions_load() {
    let plugin = factory(|api| {
        api.register_mcp_server(
            "plugin",
            json!({ "url": "http://plugin.invalid", "exposure": "direct" }),
        )
    });
    let plugins = setup_plugins(vec![plugin], Vec::new()).await;
    plugins.harness.set_responses(vec![text("ready")]);
    prompt(&plugins.harness, "start").await;
    let connected: Vec<(String, Option<&str>)> = plugins
        .connected
        .lock()
        .iter()
        .map(|entry| (entry.name.clone(), entry.scope.map(|scope| scope.as_str())))
        .collect();
    assert_eq!(connected, [("plugin".to_owned(), Some("extension"))]);
    assert!(
        plugins
            .harness
            .session
            .get_active_tool_names()
            .contains(&"mcp__plugin__search".to_owned())
    );
}

#[tokio::test]
async fn connects_and_disconnects_servers_registered_during_the_session() {
    let captured: Arc<Mutex<Option<pixy_core::core::extensions::ExtensionAPI>>> = Arc::default();
    let slot = captured.clone();
    let plugin = factory(move |api| {
        *slot.lock() = Some(api);
        Ok(())
    });
    let plugins = setup_plugins(vec![plugin], Vec::new()).await;
    let api = captured.lock().clone().expect("the extension API");
    api.register_mcp_server("late", json!({ "url": "http://late.invalid" }))
        .unwrap();
    wait_for(|| {
        plugins
            .harness
            .session
            .get_callable_tool_names()
            .contains(&"mcp__late__search".to_owned())
    })
    .await;
    let names: Vec<String> = plugins
        .connected
        .lock()
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    assert_eq!(names, ["late"]);
    assert!(
        plugins
            .harness
            .session
            .get_active_tool_names()
            .contains(&"codemode".to_owned())
    );

    api.unregister_mcp_server("late").unwrap();
    wait_for(|| {
        !plugins
            .harness
            .session
            .get_callable_tool_names()
            .contains(&"mcp__late__search".to_owned())
    })
    .await;
}

#[tokio::test]
async fn prefers_the_mcp_json_server_over_a_registered_server_of_the_same_namespace() {
    for name in ["my-docs", "my_docs"] {
        let configured = McpServerEntry {
            name: "my-docs".to_owned(),
            config: validate_mcp_server_config(
                "my-docs",
                &json!({ "url": "http://config.invalid" }),
            )
            .unwrap(),
            source: "mcp.json".to_owned(),
            scope: None,
            override_path: None,
        };
        let plugin = factory(move |api| {
            api.register_mcp_server(name, json!({ "url": "http://plugin.invalid" }))
        });
        let plugins = setup_plugins(vec![plugin], vec![configured.clone()]).await;
        wait_for(|| *plugins.connected.lock() == [configured.clone()]).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(*plugins.connected.lock(), [configured]);
    }
}

#[tokio::test]
async fn reports_registered_servers_when_no_extension_connects_them() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            api.register_mcp_server("orphan", json!({ "url": "http://orphan.invalid" }))
        })],
        ..Default::default()
    })
    .await;
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = errors.clone();
    harness
        .session
        .bind_extensions(ExtensionBindings {
            on_error: Some(Arc::new(move |error| {
                record.lock().push(error.error.clone())
            })),
            ..ExtensionBindings::default()
        })
        .await;
    let errors = errors.lock();
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].contains("MCP server \"orphan\" is registered, but no loaded extension"),
        "{}",
        errors[0]
    );
}

struct Resumed {
    harness: Harness,
    connected: Arc<Mutex<Vec<String>>>,
}

async fn setup_resumable(
    session_manager: Option<pixy_core::core::session_manager::SharedSession>,
    plugins: Vec<crate::session_support::Factory>,
    initialize_delay: Delay,
) -> Resumed {
    let connected: Arc<Mutex<Vec<String>>> = Arc::default();
    let servers: Arc<Mutex<Vec<InMemoryTransport>>> = Arc::default();
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let entry = McpServerEntry {
        name: "docs".to_owned(),
        config: validate_mcp_server_config(
            "docs",
            &json!({ "url": "http://unused.invalid", "exposure": "deferred" }),
        )
        .unwrap(),
        source: "test".to_owned(),
        scope: None,
        override_path: None,
    };
    let record = connected.clone();
    let fake = FakeOptions {
        initialize_delay,
        ..FakeOptions::default()
    };
    let mcp = create_mcp_extension(McpExtensionOptions {
        load_config: Some(Arc::new(move |_ctx| LoadedMcpConfig {
            servers: vec![entry.clone()],
            errors: Vec::new(),
            auto_enable_codemode: None,
            project_config: None,
        })),
        create_transport: Some(Arc::new(move |entry, _cwd, _auth| {
            record.lock().push(entry.name.clone());
            let transport = create_fake_server(&calls, &fake, &servers);
            async move { Ok(CreatedTransport::new(transport)) }.boxed()
        })),
        ..McpExtensionOptions::default()
    });
    let search = create_tool_search_extension();
    let mut extension_factories = plugins;
    extension_factories.push(factory(search));
    extension_factories.push(factory(mcp));
    let harness = create_harness(HarnessOptions {
        session_manager,
        extension_factories,
        uses_default_tools: true,
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    Resumed { harness, connected }
}

async fn load_docs_search(harness: &Harness) {
    harness.set_responses(vec![
        tool_use(
            "tool_search",
            json!({ "query": "search the docs", "limit": 1 }),
        ),
        text("loaded"),
    ]);
    prompt(harness, "load").await;
    assert!(
        harness
            .session
            .get_active_tool_names()
            .contains(&"mcp__docs__search".to_owned())
    );
}

fn active(harness: &Harness) -> Vec<String> {
    harness.session.get_active_tool_names()
}

#[tokio::test]
async fn declares_tools_tool_search_loaded_again_on_resume_once_their_server_connects() {
    let first = setup_resumable(None, Vec::new(), Delay::None).await;
    load_docs_search(&first.harness).await;

    let second = setup_resumable(
        Some(first.harness.session_manager.clone()),
        Vec::new(),
        Delay::None,
    )
    .await;
    wait_for(|| active(&second.harness).contains(&"mcp__docs__search".to_owned())).await;
    second.harness.set_responses(vec![
        tool_use("mcp__docs__search", json!({ "query": "again" })),
        text("done"),
    ]);
    prompt(&second.harness, "use it").await;
    assert_eq!(
        result_text(&tool_result(&second.harness, "mcp__docs__search")),
        "again guide\nagain faq"
    );
    let removals: Vec<Value> = system_messages(&second.harness)
        .into_iter()
        .filter(|message| {
            message["toolsRemoved"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty())
        })
        .collect();
    assert!(removals.is_empty());
}

#[tokio::test]
async fn resume_after_search_restores_declaration_and_callable_order() {
    let first = setup_resumable(None, Vec::new(), Delay::None).await;
    load_docs_search(&first.harness).await;
    let active_before = active(&first.harness);
    let declared_before = current_declarations(&first.harness);
    let callable_before = first.harness.session.get_callable_tool_names();
    assert_eq!(
        declared_before,
        [
            "read",
            "bash",
            "edit",
            "write",
            "grep",
            "find",
            "webfetch",
            "tool_search",
            "mcp__docs__search",
        ]
    );
    assert_eq!(
        callable_before,
        [
            "read",
            "bash",
            "edit",
            "write",
            "grep",
            "find",
            "webfetch",
            "mcp__docs__search",
            "mcp__docs__fail",
            "mcp__docs__shot",
        ]
    );

    let second = setup_resumable(
        Some(first.harness.session_manager.clone()),
        Vec::new(),
        Delay::None,
    )
    .await;
    wait_for(|| active(&second.harness).contains(&"mcp__docs__search".to_owned())).await;
    second.harness.set_responses(vec![text("resumed")]);
    prompt(&second.harness, "resume after search").await;
    assert_eq!(active(&second.harness), active_before);
    assert_eq!(current_declarations(&second.harness), declared_before);
    assert_eq!(
        second.harness.session.get_callable_tool_names(),
        callable_before
    );
    assert!(
        system_messages(&second.harness)
            .iter()
            .all(|message| { message["toolsRemoved"].as_array().is_none_or(Vec::is_empty) })
    );
}

fn set_loadout_extension(loadout: Option<Vec<String>>) -> crate::session_support::Factory {
    factory(move |api| {
        let loadout = loadout.clone();
        let handle = api.clone();
        api.on_sync::<pixy_core::core::extensions::SessionStartEvent>(move |_event, _ctx| {
            let names = match &loadout {
                Some(loadout) => loadout.clone(),
                None => {
                    let mut names = handle.get_active_tools()?;
                    names.push("read".to_owned());
                    names
                }
            };
            handle.set_active_tools(names)?;
            Ok(None)
        })?;
        Ok(())
    })
}

#[tokio::test]
async fn drops_or_keeps_restored_tools_when_an_extension_sets_the_loadout_before_they_register() {
    for (loadout, kept) in [(Some(strings(&["read"])), false), (None, true)] {
        let first = setup_resumable(None, Vec::new(), Delay::None).await;
        load_docs_search(&first.harness).await;
        let second = setup_resumable(
            Some(first.harness.session_manager.clone()),
            vec![set_loadout_extension(loadout)],
            Delay::None,
        )
        .await;
        wait_for(|| tool_names(&second.harness).contains(&"mcp__docs__search".to_owned())).await;
        assert_eq!(
            active(&second.harness).contains(&"mcp__docs__search".to_owned()),
            kept
        );
    }
}

fn drop_loader() -> crate::session_support::Factory {
    factory(|api| {
        let mut loader = crate::session_support::text_tool("loader", |_| {
            Box::pin(async { Ok(crate::session_support::text_result("")) })
        });
        loader.declaration = Arc::new(pixy_ai::types::Tool {
            name: "loader".to_owned(),
            description: "Loads the extension's tools.".to_owned(),
            parameters: json!({ "type": "object", "properties": {} }),
            constrained_sampling: None,
        });
        api.register_tool(loader)?;
        let handle = api.clone();
        api.on_sync::<pixy_core::core::extensions::SessionStartEvent>(move |_event, _ctx| {
            let names = handle
                .get_active_tools()?
                .into_iter()
                .filter(|name| name != "loader")
                .collect();
            handle.set_active_tools(names)?;
            Ok(None)
        })?;
        Ok(())
    })
}

#[tokio::test]
async fn keeps_restored_tools_when_an_extension_deactivates_only_its_own_tool_before_they_register()
{
    let first = setup_resumable(None, vec![drop_loader()], Delay::None).await;
    load_docs_search(&first.harness).await;
    let second = setup_resumable(
        Some(first.harness.session_manager.clone()),
        vec![drop_loader()],
        Delay::None,
    )
    .await;
    wait_for(|| tool_names(&second.harness).contains(&"mcp__docs__search".to_owned())).await;
    assert!(active(&second.harness).contains(&"mcp__docs__search".to_owned()));
    assert!(!active(&second.harness).contains(&"loader".to_owned()));
}

#[tokio::test]
async fn keeps_tools_tool_search_loaded_after_reload_when_an_extension_deactivates_only_its_own_tool()
 {
    let resumed = setup_resumable(None, vec![drop_loader()], Delay::None).await;
    load_docs_search(&resumed.harness).await;
    resumed
        .harness
        .session
        .reload(Default::default())
        .await
        .unwrap();
    wait_for(|| *resumed.connected.lock() == ["docs", "docs"]).await;
    wait_for(|| active(&resumed.harness).contains(&"mcp__docs__search".to_owned())).await;
    assert!(!active(&resumed.harness).contains(&"loader".to_owned()));
}

#[tokio::test]
async fn does_not_activate_restored_tools_that_register_after_the_next_prompt_starts() {
    let first = setup_resumable(None, Vec::new(), Delay::None).await;
    load_docs_search(&first.harness).await;
    let second = setup_resumable(
        Some(first.harness.session_manager.clone()),
        Vec::new(),
        Delay::Millis(200),
    )
    .await;
    second.harness.set_responses(vec![text("done")]);
    prompt(&second.harness, "go").await;
    wait_for(|| tool_names(&second.harness).contains(&"mcp__docs__search".to_owned())).await;
    assert!(!active(&second.harness).contains(&"mcp__docs__search".to_owned()));
}

#[tokio::test]
async fn declares_tools_tool_search_loaded_again_after_reload() {
    let resumed = setup_resumable(None, Vec::new(), Delay::None).await;
    load_docs_search(&resumed.harness).await;
    resumed
        .harness
        .session
        .reload(Default::default())
        .await
        .unwrap();
    wait_for(|| *resumed.connected.lock() == ["docs", "docs"]).await;
    wait_for(|| active(&resumed.harness).contains(&"mcp__docs__search".to_owned())).await;
}

#[tokio::test]
async fn does_not_declare_unnamed_mcp_tools_restored_from_the_transcript() {
    let first = setup("direct", SetupOptions::default()).await;
    first.harness.set_responses(vec![text("one"), text("two")]);
    prompt(&first.harness, "first").await;
    prompt(&first.harness, "second").await;
    assert!(declared_tool_names(&first.harness).contains(&"mcp__docs__search".to_owned()));

    let second = setup(
        "direct",
        SetupOptions {
            allowed_tool_names: Some(strings(&["read", "codemode"])),
            session_manager: Some(first.harness.session_manager.clone()),
            ..Default::default()
        },
    )
    .await;
    let first_assistant = second
        .harness
        .session_manager
        .lock()
        .get_entries()
        .into_iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "assistant")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .expect("an assistant entry");
    second
        .harness
        .session
        .navigate_tree(&first_assistant, Default::default())
        .await
        .unwrap();
    assert!(second.harness.session.get_active_tool_names().is_empty());
    assert!(tool_names(&second.harness).contains(&"mcp__docs__search".to_owned()));
}

fn other_codemode(reaches: bool) -> crate::session_support::Factory {
    factory(move |api| {
        let mut tool = crate::session_support::text_tool("codemode", |_| {
            Box::pin(async { Ok(crate::session_support::text_result("")) })
        });
        tool.options.default_active = Some(false);
        if reaches {
            tool.options.reaches_tools =
                Some(Arc::new(|_| pixy_core::core::extensions::ToolReach::All));
        }
        api.register_tool(tool)
    })
}

#[tokio::test]
async fn activates_another_extension_s_codemode_tool_when_it_reaches_other_tools() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            extension_factories: vec![other_codemode(true)],
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("ready")]);
    prompt(&mcp.harness, "start").await;
    assert_eq!(mcp.harness.session.get_active_tool_names(), ["codemode"]);
}

#[tokio::test]
async fn does_not_activate_another_extension_s_tool_named_codemode() {
    let mcp = setup(
        "codemode",
        SetupOptions {
            extension_factories: vec![other_codemode(false)],
            ..Default::default()
        },
    )
    .await;
    mcp.harness.set_responses(vec![text("ready")]);
    prompt(&mcp.harness, "start").await;
    assert!(mcp.harness.session.get_active_tool_names().is_empty());
}

#[test]
fn rejects_names_another_extension_registered() {
    use pixy_core::core::{extensions::ExtensionRunner, session_environment::SessionEnvironment};

    let runner = ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None));
    runner
        .register_extension("first", |api| {
            api.register_mcp_server("taken", json!({ "url": "http://x.invalid" }))?;
            api.register_mcp_server("taken", json!({ "url": "http://y.invalid" }))?;
            api.register_mcp_server("my-server", json!({ "url": "http://x.invalid" }))
        })
        .unwrap();
    let taken = runner
        .register_extension("second", |api| {
            api.register_mcp_server("taken", json!({ "url": "http://z.invalid" }))
        })
        .unwrap_err();
    assert!(
        taken.contains("MCP server \"taken\" is already registered by extension"),
        "{taken}"
    );
    let clash = runner
        .register_extension("third", |api| {
            api.register_mcp_server("my_server", json!({ "url": "http://z.invalid" }))
        })
        .unwrap_err();
    assert!(
        clash.contains("MCP server \"my_server\" conflicts with registered server \"my-server\""),
        "{clash}"
    );
}
