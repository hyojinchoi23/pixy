use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::{FutureExt, StreamExt};
use parking_lot::Mutex;
use pixy_ai::{
    auth::types::{
        AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt, LoginOptions,
        OAuthCredential,
    },
    types::{AssistantMessageEvent, Model, SimpleStreamOptions, StopReason, TranscriptContext},
};
use pixy_core::core::{
    extensions::*, messages::AgentMessage, provider_composer::ProviderConfigInput,
    session_environment::SessionEnvironment,
};
use pixy_identity::{EXTENSION_AI_MODULE, EXTENSION_VIRTUAL_MODEL_API};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn environment() -> SessionEnvironment {
    SessionEnvironment::new("/work", "/home", |_| None)
}

fn write_temp(name: &str, text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, text).unwrap();
    (dir, path)
}

fn load(path: &Path) -> LoadedExtensionPaths {
    let result = load_extensions(
        std::slice::from_ref(&path.to_path_buf()),
        Path::new("/work"),
        &environment(),
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    result
}

#[derive(Default)]
struct Providers {
    registered: Mutex<Vec<(String, ProviderConfigInput)>>,
    unregistered: Mutex<Vec<String>>,
    virtual_models: Mutex<Vec<VirtualModelDefinition>>,
}

async fn bind_providers(runner: &ExtensionRunner) -> Arc<Providers> {
    let providers = Arc::new(Providers::default());
    let (register, unregister, virtual_model) =
        (providers.clone(), providers.clone(), providers.clone());
    runner
        .bind_core(CoreBindings {
            providers: ProviderActions {
                register_provider: Some(Arc::new(move |name, config| {
                    register.registered.lock().push((name.to_owned(), config));
                    Ok(())
                })),
                unregister_provider: Some(Arc::new(move |name| {
                    unregister.unregistered.lock().push(name.to_owned());
                    Ok(())
                })),
                register_virtual_model: Some(Arc::new(move |model| {
                    virtual_model.virtual_models.lock().push(model);
                    Ok(())
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    providers
}

fn model_json() -> Value {
    json!({
        "id": "m1", "name": "M1", "api": "custom-api", "provider": "custom",
        "baseUrl": "https://example.test", "input": ["text"], "reasoning": false,
        "cost": { "input": 1, "output": 2, "cacheRead": 0, "cacheWrite": 0 },
        "contextWindow": 1000, "maxTokens": 100
    })
}

const PROVIDER_EXTENSION: &str = r#"
import { AssistantMessageEventStream } from "$AI_MODULE";

export default function (pixy) {
  pixy.registerProvider("custom", {
    baseUrl: "https://example.test",
    apiKey: "test-key",
    api: "custom-api",
    models: [
      { id: "m1", name: "M1", reasoning: false, input: ["text"],
        cost: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 }, contextWindow: 1000, maxTokens: 100 },
    ],
    oauth: {
      name: "Custom Login",
      async login(callbacks) {
        callbacks.onAuth({ url: "https://example.test/auth", instructions: "Open it" });
        const code = await callbacks.onPrompt({ message: "Paste the code" });
        callbacks.onProgress?.("exchanging");
        return { refresh: "r-" + code, access: "a-" + code, expires: 1234 };
      },
      async refreshToken(credentials) {
        return { ...credentials, access: credentials.access + "!", expires: 5678 };
      },
      getApiKey: (credentials) => "key:" + credentials.access,
    },
    streamSimple(model, context, options) {
      const stream = new AssistantMessageEventStream();
      (async () => {
        const output = {
          role: "assistant", content: [], api: model.api, provider: model.provider, model: model.id,
          usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
            cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
          stopReason: "stop", timestamp: Date.now(),
        };
        stream.push({ type: "start", partial: output });
        output.content.push({ type: "text", text: "" });
        stream.push({ type: "text_start", contentIndex: 0, partial: output });
        output.content[0].text = "hello " + options.apiKey;
        stream.push({ type: "text_delta", contentIndex: 0, delta: output.content[0].text, partial: output });
        stream.push({ type: "text_end", contentIndex: 0, content: output.content[0].text, partial: output });
        output.usage.input = 1000000;
        output.usage.cost.input = (output.usage.input * model.cost.input) / 1000000;
        stream.push({ type: "done", reason: "stop", message: output });
        stream.end();
      })();
      return stream;
    },
  });
}
"#;

#[tokio::test]
async fn register_provider_passes_models_stream_and_oauth_to_the_core() {
    let (_dir, path) = write_temp(
        "provider.ts",
        &PROVIDER_EXTENSION.replace("$AI_MODULE", EXTENSION_AI_MODULE),
    );
    let result = load(&path);
    let providers = bind_providers(&result.runner).await;
    let registered = providers.registered.lock().clone();
    let [(name, config)] = registered.as_slice() else {
        panic!("expected one provider");
    };
    assert_eq!(name, "custom");
    assert_eq!(config.base_url.as_deref(), Some("https://example.test"));
    assert_eq!(config.api_key.as_deref(), Some("test-key"));
    assert_eq!(config.api.as_deref(), Some("custom-api"));
    assert_eq!(config.models.as_ref().unwrap()[0].id, "m1");

    let stream = config.stream_simple.clone().unwrap();
    let model: Model = serde_json::from_value(model_json()).unwrap();
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("secret".to_owned());
    let mut events = stream(Arc::new(model), TranscriptContext::default(), options).unwrap();
    let mut kinds = Vec::new();
    let mut last = None;
    while let Some(event) = events.next().await {
        kinds.push(
            serde_json::to_value(&event).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
        last = Some(event);
    }
    assert_eq!(
        kinds,
        ["start", "text_start", "text_delta", "text_end", "done"]
    );
    let Some(AssistantMessageEvent::Done { reason, message }) = last else {
        panic!("expected done");
    };
    assert_eq!(reason, StopReason::Stop);
    message.read(|message| {
        assert_eq!(
            serde_json::to_value(&message.content).unwrap()[0]["text"],
            "hello secret"
        );
        assert_eq!(message.usage.cost.input, 1.0);
    });
    let result = events.result().await.unwrap();
    result.read(|message| assert_eq!(message.model, "m1"));
}

struct Interaction {
    events: Mutex<Vec<String>>,
}

impl AuthInteraction for Interaction {
    fn prompt(&self, prompt: AuthPrompt, _signal: CancellationToken) -> AuthFuture<'_, String> {
        let AuthPrompt::Text { message, .. } = prompt else {
            return async {
                Err(AuthError::new(
                    AuthErrorKind::Cancelled,
                    "unsupported prompt",
                ))
            }
            .boxed();
        };
        self.events.lock().push(format!("prompt:{message}"));
        async { Ok("42".to_owned()) }.boxed()
    }

    fn notify(&self, event: AuthEvent) {
        let line = match event {
            AuthEvent::AuthUrl { url, instructions } => {
                format!("auth:{url}:{}", instructions.unwrap_or_default())
            }
            AuthEvent::Progress { message } => format!("progress:{message}"),
            _ => "other".to_owned(),
        };
        self.events.lock().push(line);
    }
}

#[tokio::test]
async fn oauth_login_refresh_and_api_key_run_through_the_extension() {
    let (_dir, path) = write_temp(
        "provider.ts",
        &PROVIDER_EXTENSION.replace("$AI_MODULE", EXTENSION_AI_MODULE),
    );
    let result = load(&path);
    let providers = bind_providers(&result.runner).await;
    let oauth = providers.registered.lock()[0].1.oauth.clone().unwrap();
    assert_eq!(oauth.name(), "Custom Login");

    let interaction = Interaction {
        events: Mutex::default(),
    };
    let signal = CancellationToken::new();
    let credential = oauth
        .login(&interaction, LoginOptions::default(), &signal)
        .await
        .unwrap();
    assert_eq!(
        (credential.refresh.as_str(), credential.access.as_str()),
        ("r-42", "a-42")
    );
    assert_eq!(
        *interaction.events.lock(),
        [
            "auth:https://example.test/auth:Open it",
            "prompt:Paste the code",
            "progress:exchanging",
        ]
    );
    let refreshed: OAuthCredential = oauth.refresh(&credential, &signal).await.unwrap();
    assert_eq!(refreshed.access, "a-42!");
    assert_eq!(refreshed.expires, 5678.0);
    let auth = oauth.to_auth(&refreshed).await.unwrap();
    assert_eq!(auth.api_key.as_deref(), Some("key:a-42!"));
}

#[tokio::test]
async fn a_stream_that_throws_ends_with_an_error_event() {
    let (_dir, path) = write_temp(
        "provider.ts",
        r#"export default function (pixy) {
  pixy.registerProvider("broken", {
    baseUrl: "https://example.test", apiKey: "k", api: "broken-api",
    models: [{ id: "b", name: "B", reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 10, maxTokens: 10 }],
    streamSimple() { throw new Error("boom"); },
  });
}"#,
    );
    let result = load(&path);
    let providers = bind_providers(&result.runner).await;
    let stream = providers.registered.lock()[0]
        .1
        .stream_simple
        .clone()
        .unwrap();
    let mut model = model_json();
    model["api"] = json!("broken-api");
    let model: Model = serde_json::from_value(model).unwrap();
    let mut events = stream(
        Arc::new(model),
        TranscriptContext::default(),
        SimpleStreamOptions::default(),
    )
    .unwrap();
    let event = events.next().await.unwrap();
    let AssistantMessageEvent::Error { reason, error } = event else {
        panic!("expected error");
    };
    assert_eq!(reason, StopReason::Error);
    error.read(|message| assert_eq!(message.error_message.as_deref(), Some("boom")));
}

#[tokio::test]
async fn unregister_provider_reaches_the_core() {
    let (_dir, path) = write_temp(
        "unregister.ts",
        r#"export default function (pixy) {
  pixy.registerProvider("gone", { baseUrl: "https://example.test", apiKey: "k", api: "openai-completions",
    models: [{ id: "g", name: "G", reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 10, maxTokens: 10 }] });
  pixy.registerCommand("drop", { handler: async () => { pixy.unregisterProvider("other"); } });
}"#,
    );
    let result = load(&path);
    let providers = bind_providers(&result.runner).await;
    assert_eq!(providers.registered.lock()[0].0, "gone");
    let command = result.runner.get_command("drop").unwrap();
    let ctx = ExtensionCommandContext {
        session: result.runner.create_context(),
    };
    (command.command.options.handler)((String::new(), ctx))
        .await
        .unwrap();
    assert_eq!(*providers.unregistered.lock(), ["other"]);
}

#[tokio::test]
async fn mcp_servers_register_and_list() {
    let (_dir, path) = write_temp(
        "mcp.ts",
        r#"export default function (pixy) {
  pixy.registerMcpServer("docs", { url: "https://mcp.example.test/docs" });
  pixy.registerMcpServer("local", { command: "node", args: ["server.js"] });
  pixy.unregisterMcpServer("local");
  pixy.registerCommand("servers", { handler: async () => {
    pixy.appendEntry("servers", pixy.getMcpServers().map((server) => server.name));
  } });
}"#,
    );
    let result = load(&path);
    bind_providers(&result.runner).await;
    let servers = result.runner.get_mcp_servers();
    let names: Vec<_> = servers.iter().map(|server| server.name.as_str()).collect();
    assert_eq!(names, ["docs"]);
    assert_eq!(servers[0].config["url"], "https://mcp.example.test/docs");
}

#[tokio::test]
async fn invalid_mcp_config_is_a_load_error() {
    let (_dir, path) = write_temp(
        "mcp.ts",
        r#"export default function (pixy) { pixy.registerMcpServer("bad", { nothing: true }); }"#,
    );
    let result = load_extensions(
        std::slice::from_ref(&path),
        Path::new("/work"),
        &environment(),
    );
    assert!(
        result.errors[0].error.contains("Invalid MCP server"),
        "{:?}",
        result.errors
    );
}

#[test]
fn unsupported_mcp_client_registration_is_a_load_error() {
    let (_dir, path) = write_temp(
        "mcp.ts",
        r#"export default function (pixy) {
  pixy.registerMcpServer("docs", {
    url: "https://mcp.example.test/docs",
    oauth: { clientRegistration: "cimd", callbackUrl: "http://localhost/callback" },
  });
}"#,
    );
    let result = load_extensions(
        std::slice::from_ref(&path),
        Path::new("/work"),
        &environment(),
    );
    let [error] = result.errors.as_slice() else {
        panic!("{:?}", result.errors);
    };
    assert!(
        error.error.lines().any(|line| line.ends_with(
            "oauth.clientRegistration \"cimd\" is not supported: there are no Client ID Metadata Documents"
        )),
        "{error:?}"
    );
}

#[tokio::test]
async fn virtual_models_route_through_the_extension() {
    let (_dir, path) = write_temp(
        "virtual.ts",
        r#"export default function (pixy) {
  pixy.registerVirtualModel({
    provider: "router", id: "auto", name: "Auto", thinkingLevels: ["off", "high"], contextWindow: 5000,
    route(request, ctx) {
      const target = { ...request.model, id: "physical", api: "openai-completions", provider: "real" };
      return { model: target, thinkingLevel: "high", state: { seen: (request.state?.seen ?? 0) + 1, reason: request.reason } };
    },
  });
}"#,
    );
    let result = load(&path);
    let providers = bind_providers(&result.runner).await;
    let definition = providers.virtual_models.lock()[0].clone();
    assert_eq!(
        (definition.provider.as_str(), definition.id.as_str()),
        ("router", "auto")
    );
    assert_eq!(definition.context_window, Some(5000));
    assert_eq!(definition.thinking_levels.as_ref().unwrap().len(), 2);
    let mut virtual_model = model_json();
    virtual_model["id"] = json!("auto");
    virtual_model["api"] = json!(EXTENSION_VIRTUAL_MODEL_API);
    let request = ModelRouteRequest {
        model: Arc::new(serde_json::from_value(virtual_model).unwrap()),
        thinking_level: pixy_ai::types::ThinkingLevel::Off,
        reason: ModelRouteReason::User,
        previous: None,
        failed: None,
        state: Some(json!({ "seen": 2 })),
        messages: vec![AgentMessage::new(
            json!({ "role": "user", "content": "hi", "timestamp": 1 }),
        )],
        signal: None,
    };
    let route = (definition.route)((request, result.runner.create_context()))
        .await
        .unwrap();
    assert_eq!(route.selection.model.id, "physical");
    assert_eq!(
        route.selection.thinking_level,
        Some(pixy_ai::types::ThinkingLevel::High)
    );
    assert_eq!(route.state, Some(json!({ "seen": 3, "reason": "user" })));
}

const RENDERER_EXTENSION: &str = r#"
const Text = (text) => ({ render: () => [text], invalidate() {} });

export default function (pixy) {
  pixy.registerMessageRenderer("note", (message, options, theme) => Text(" " + theme.fg("accent", `${message.content}:${options.expanded}`)));
  pixy.registerEntryRenderer("entry", (entry) => Text("entry " + entry.customType));
  pixy.registerMarkdownTransformer((markdown, context) => `${context.messageType}|${markdown.toUpperCase()}`, {
    messageTypes: ["assistant", "custom"],
  });
  pixy.registerToolRenderer((toolName) =>
    toolName === "echo"
      ? {
          renderCall: (args) => Text(`call ${args.value}`),
          renderResult: (result, options) => Text(`result ${result.content[0].text} ${options.expanded}`),
        }
      : undefined,
  );
  pixy.registerTool({
    name: "echo", label: "Echo", description: "Echo", parameters: { type: "object", properties: {} },
    execute: async () => ({ content: [{ type: "text", text: "ok" }] }),
    renderCall: (args) => ({ render: () => [], invalidate() {} }),
  });
}
"#;

fn component_lines(component: &RenderComponent, width: usize) -> Vec<String> {
    component
        .downcast_ref::<JsRenderComponent>()
        .expect("a JS component")
        .render(width)
        .unwrap()
}

#[tokio::test]
async fn message_and_entry_renderers_produce_lines_for_rpc_clients() {
    let (_dir, path) = write_temp("renderers.ts", RENDERER_EXTENSION);
    let result = load(&path);
    bind_providers(&result.runner).await;
    let renderer = result.runner.get_message_renderer("note").unwrap();
    let message = AgentMessage::new(
        json!({ "role": "custom", "customType": "note", "content": "hi", "display": true, "timestamp": 1 }),
    );
    let options = RenderOptions {
        expanded: true,
        ..RenderOptions::default()
    };
    let component = renderer(&message, &options).unwrap();
    assert_eq!(component_lines(&component, 12), [" hi:true"]);
    assert!(result.runner.get_message_renderer("missing").is_none());
}

#[tokio::test]
async fn markdown_transformers_run_in_the_extension() {
    let (_dir, path) = write_temp("renderers.ts", RENDERER_EXTENSION);
    let result = load(&path);
    bind_providers(&result.runner).await;
    let transformers = result.runner.get_markdown_transformers();
    assert_eq!(transformers.len(), 1);
    let context = MarkdownTransformContext {
        message_type: MarkdownMessageType::Assistant,
        is_streaming: false,
        available_width: 80,
        message_id: None,
        timestamp: None,
    };
    assert_eq!((transformers[0])("a *b*", &context), "assistant|A *B*");
}

#[tokio::test]
async fn tool_renderers_resolve_by_tool_name() {
    let (_dir, path) = write_temp("renderers.ts", RENDERER_EXTENSION);
    let result = load(&path);
    bind_providers(&result.runner).await;
    let renderers = result
        .runner
        .resolve_tool_renderers("echo", || None)
        .unwrap();
    let context = ToolRenderContext::default();
    let call = renderers.render_call.unwrap()(&json!({ "value": "x" }), &context);
    assert_eq!(component_lines(&call, 10), ["call x"]);
    assert!(
        result
            .runner
            .resolve_tool_renderers("other", || None)
            .is_none()
    );
}

#[derive(Default)]
struct ComponentUi {
    footer: Mutex<Vec<Option<RenderComponent>>>,
    header: Mutex<Vec<Option<RenderComponent>>>,
    widgets: Mutex<Vec<RenderComponent>>,
    indicator: Mutex<Vec<bool>>,
    custom: Mutex<Vec<Value>>,
}

impl ExtensionUIContext for ComponentUi {
    fn update(&self, update: UiUpdate) {
        match update {
            UiUpdate::Footer(component) => self.footer.lock().push(component),
            UiUpdate::Header(component) => self.header.lock().push(component),
            UiUpdate::Widget {
                content: Some(WidgetContent::Component(component)),
                ..
            } => self.widgets.lock().push(component),
            UiUpdate::WorkingIndicator(indicator) => {
                self.indicator.lock().push(indicator.is_some())
            }
            _ => {}
        }
    }

    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        if let UiRequest::Custom { options, .. } = request {
            self.custom.lock().push(options);
        }
        let answer: RenderComponent = Arc::new(json!({ "picked": 3 }));
        async move { Ok(UiResponse::Custom(answer)) }.boxed()
    }
}

#[tokio::test]
async fn entry_renderers_register_by_custom_type() {
    let (_dir, path) = write_temp("renderers.ts", RENDERER_EXTENSION);
    let result = load(&path);
    bind_providers(&result.runner).await;
    assert!(result.runner.get_entry_renderer("entry").is_some());
    assert!(result.runner.get_entry_renderer("note").is_none());
}

const BUILT_IN_OVERRIDE_EXTENSION: &str = r#"
const Text = (text) => ({ render: () => [text], invalidate() {} });
const parameters = { type: "object", properties: { path: { type: "string" } }, required: ["path"] };

export default function (pixy) {
  for (const name of ["read", "bash"]) {
    pixy.registerTool({
      name, label: name, description: `${name} tool`, parameters,
      execute: async () => ({ content: [{ type: "text", text: "ok" }] }),
      renderCall: (args, theme) => Text(theme.fg("accent", `${name} ${args.path}`)),
      renderResult: (result) => Text(result.content[0].text),
    });
  }
}"#;

#[tokio::test]
async fn tools_registered_under_a_built_in_name_carry_their_renderers() {
    let (_dir, path) = write_temp("override.ts", BUILT_IN_OVERRIDE_EXTENSION);
    let result = load(&path);
    bind_providers(&result.runner).await;
    for name in ["read", "bash"] {
        let tool = result.runner.get_tool_definition(name).unwrap();
        assert_eq!(tool.name(), name);
        assert!(tool.options.renderers.render_call.is_some(), "{name}");
        assert!(tool.options.renderers.render_result.is_some(), "{name}");
        assert!(tool.declaration.parameters["properties"].is_object());
    }
    let tool = result.runner.get_tool_definition("read").unwrap();
    let render = tool.options.renderers.render_call.clone().unwrap();
    let component = render(
        &json!({ "path": "src/lib.rs" }),
        &ToolRenderContext::default(),
    );
    assert_eq!(component_lines(&component, 30), ["read src/lib.rs"]);
}

const FOOTER_EXTENSION: &str = r#"
export default function (pixy) {
  let enabled = false;
  pixy.registerCommand("footer", { handler: async (_args, ctx) => {
    enabled = !enabled;
    if (enabled) {
      ctx.ui.setFooter((tui, theme, data) => ({ dispose() {}, invalidate() {}, render: () => ["footer"] }));
    } else {
      ctx.ui.setFooter(undefined);
    }
  } });
}"#;

#[tokio::test]
async fn set_footer_installs_and_clears_the_footer() {
    let (_dir, path) = write_temp("footer.ts", FOOTER_EXTENSION);
    let result = load(&path);
    bind_providers(&result.runner).await;
    let ui = Arc::new(ComponentUi::default());
    result
        .runner
        .set_ui_context(Some(ui.clone()), ExtensionMode::Rpc);
    let command = result.runner.get_command("footer").unwrap();
    let run = || {
        let ctx = ExtensionCommandContext {
            session: result.runner.create_context(),
        };
        (command.command.options.handler.clone())((String::new(), ctx))
    };
    run().await.unwrap();
    run().await.unwrap();
    let footers = ui.footer.lock();
    assert_eq!(
        component_lines(footers[0].as_ref().unwrap(), 10),
        ["footer"]
    );
    assert!(footers[1].is_none());
}

#[tokio::test]
async fn ui_components_reach_the_ui_context_as_lines() {
    let (_dir, path) = write_temp(
        "ui.ts",
        r#"const Text = (text) => ({ render: () => [text], invalidate() {} });
export default function (pixy) {
  pixy.registerCommand("ui", { handler: async (_args, ctx) => {
    ctx.ui.setFooter((tui, theme, data) => Text("footer " + data.getGitBranch()));
    ctx.ui.setHeader(() => ({ render: () => [], invalidate() {} }));
    ctx.ui.setWidget("w", (tui, theme) => Text("widget"), { placement: "belowEditor" });
    ctx.ui.setWorkingIndicator({ frames: ["a", "b"], intervalMs: 50 });
    const picked = await ctx.ui.custom((tui, theme, kb, done) => Text("custom"), { overlay: true });
    ctx.ui.notify(JSON.stringify({ picked }));
  } });
}"#,
    );
    let result = load(&path);
    bind_providers(&result.runner).await;
    let ui = Arc::new(ComponentUi::default());
    struct Notes(Mutex<Vec<String>>, Arc<ComponentUi>);
    impl ExtensionUIContext for Notes {
        fn notify(&self, message: &str, _level: Option<NotificationLevel>) {
            self.0.lock().push(message.to_owned());
        }
        fn update(&self, update: UiUpdate) {
            self.1.update(update);
        }
        fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
            self.1.prompt(request)
        }
    }
    let notes = Arc::new(Notes(Mutex::default(), ui.clone()));
    result
        .runner
        .set_ui_context(Some(notes.clone()), ExtensionMode::Rpc);
    let command = result.runner.get_command("ui").unwrap();
    let ctx = ExtensionCommandContext {
        session: result.runner.create_context(),
    };
    (command.command.options.handler)((String::new(), ctx))
        .await
        .unwrap();

    let footer = ui.footer.lock()[0].clone().unwrap();
    assert_eq!(component_lines(&footer, 12), ["footer null"]);
    assert!(ui.header.lock()[0].is_some());
    assert_eq!(component_lines(&ui.widgets.lock()[0], 8), ["widget"]);
    assert_eq!(*ui.indicator.lock(), [true]);
    assert_eq!(ui.custom.lock()[0], json!({ "overlay": true }));
    assert_eq!(*notes.0.lock(), [r#"{"picked":{"picked":3}}"#]);
}

struct NoteUi {
    notes: Mutex<Vec<String>>,
    keystrokes: Vec<&'static str>,
}

impl NoteUi {
    fn new(keystrokes: Vec<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            notes: Mutex::default(),
            keystrokes,
        })
    }
}

impl ExtensionUIContext for NoteUi {
    fn notify(&self, message: &str, _level: Option<NotificationLevel>) {
        self.notes.lock().push(message.to_owned());
    }

    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        async move {
            if let UiRequest::Custom { component, .. } = request {
                let component = component.downcast_ref::<JsRenderComponent>().unwrap();
                for key in &self.keystrokes {
                    component.handle_input(key).unwrap();
                }
            }
            futures::future::pending::<()>().await;
            Ok(UiResponse::None)
        }
        .boxed()
    }
}

async fn run_command(result: &LoadedExtensionPaths, name: &str) {
    let command = result.runner.get_command(name).unwrap();
    let ctx = ExtensionCommandContext {
        session: result.runner.create_context(),
    };
    (command.command.options.handler)((String::new(), ctx))
        .await
        .unwrap();
}

#[tokio::test]
async fn custom_ui_completes_once_from_the_component_done_callback() {
    let (_dir, path) = write_temp(
        "custom.ts",
        r#"export default function (pixy) {
  pixy.registerCommand("ask", { handler: async (_args, ctx) => {
    const seen = [];
    const result = await ctx.ui.custom((tui, theme, kb, done) => ({
      render: () => ["ask"],
      handleInput(data) {
        seen.push(data);
        if (data === "y") { done({ answer: "yes" }); done({ answer: "again" }); }
      },
    }));
    ctx.ui.notify(JSON.stringify({ result, seen }));
  } });
}"#,
    );
    let result = load(&path);
    bind_providers(&result.runner).await;
    let ui = NoteUi::new(vec!["n", "y", "z"]);
    result
        .runner
        .set_ui_context(Some(ui.clone()), ExtensionMode::Rpc);
    run_command(&result, "ask").await;
    assert_eq!(
        *ui.notes.lock(),
        [r#"{"result":{"answer":"yes"},"seen":["n","y","z"]}"#]
    );
}

async fn registry_runtime(runner: &ExtensionRunner) {
    use pixy_core::core::{
        auth_storage::{AuthStorage, AuthStorageContext},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    };
    let runtime = ModelRuntime::create(
        &environment(),
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runner
        .bind_core(CoreBindings {
            model_runtime: Some(Arc::new(Mutex::new(runtime))),
            ..Default::default()
        })
        .await
        .unwrap();
}

const CATALOG_EXTENSION: &str = r#"
import { AssistantMessageEventStream } from "$AI_MODULE";

const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
const chat = (id) => ({ id, name: id, reasoning: true, input: ["text"], cost, contextWindow: 1000, maxTokens: 100 });

export default function (pixy) {
  pixy.registerProvider("openai-codex", {
    baseUrl: "https://codex.test", apiKey: "codex-key", api: "codex-test",
    models: [chat("gpt-5.6-sol"), chat("gpt-5.6-terra"), chat("gpt-5.6-luna")],
    streamSimple(model, context, options) {
      const stream = new AssistantMessageEventStream();
      const message = {
        role: "assistant", content: [{ type: "text", text: `${model.id}:${options.apiKey}:${context.messages.length}` }],
        api: model.api, provider: model.provider, model: model.id,
        usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
        stopReason: "stop", timestamp: Date.now(),
      };
      queueMicrotask(() => stream.push({ type: "done", reason: "stop", message }));
      return stream;
    },
  });
  pixy.registerProvider("typesafe", {
    baseUrl: "https://typesafe.test", apiKey: "ts-key",
    models: [{ type: "classifier", id: "jev-latest", name: "Jev", api: "typesafe-test", input: ["text"], cost, contextWindow: 1000 }],
    classifiers: {
      "typesafe-test": {
        async classify(model, context) {
          const complex = String(context.state.prompt).includes("refactor");
          return {
            api: model.api, provider: model.provider, model: model.id,
            answers: { complexity: { type: "choice", choice: complex ? "complex" : "standard",
              probabilities: { standard: complex ? 0.1 : 0.9, complex: complex ? 0.9 : 0.1 }, confidence: 0.9 } },
            stopReason: "stop", timestamp: Date.now(),
          };
        },
      },
    },
  });
  pixy.registerCommand("probe", { handler: async (_args, ctx) => {
    const registry = ctx.modelRegistry;
    const sol = registry.find("openai-codex", "gpt-5.6-sol");
    const reply = await registry.complete(sol, { messages: [{ role: "user", content: "hi", timestamp: 1 }] });
    const auth = await registry.getApiKeyAndHeaders(sol);
    ctx.ui.notify(JSON.stringify({
      text: reply.content[0].text, auth: { ok: auth.ok, apiKey: auth.apiKey },
      key: await registry.getApiKeyForProvider("openai-codex"),
      status: registry.getProviderAuthStatus("openai-codex").configured,
      name: registry.getProviderDisplayName("typesafe"),
      classifier: registry.findOfType("classifier", "typesafe", "jev-latest")?.id,
      none: registry.findOfType("image", "typesafe", "jev-latest") === undefined,
    }));
  } });
}
"#;

fn route_request(prompt: &str) -> ModelRouteRequest {
    let mut model = model_json();
    model["id"] = json!("auto");
    model["provider"] = json!("jev");
    model["api"] = json!(EXTENSION_VIRTUAL_MODEL_API);
    ModelRouteRequest {
        signal: None,
        model: Arc::new(serde_json::from_value(model).unwrap()),
        thinking_level: pixy_ai::types::ThinkingLevel::High,
        reason: ModelRouteReason::User,
        previous: None,
        failed: None,
        state: None,
        messages: vec![AgentMessage::new(
            json!({ "role": "user", "content": prompt, "timestamp": 1 }),
        )],
    }
}

const ROUTER_EXTENSION: &str = r#"
const PROVIDER = "openai-codex";
const SOL = "gpt-5.6-sol";
const TERRA = "gpt-5.6-terra";
const LUNA = "gpt-5.6-luna";

const routeTo = (request, ctx, id, state) => {
  const model = ctx.modelRegistry.find(PROVIDER, id);
  if (!model) throw new Error(`Model ${PROVIDER}/${id} is not in the catalog`);
  return { model, thinkingLevel: request.thinkingLevel, state };
};

const lastUserText = (messages) => {
  const content = messages.filter((message) => message.role === "user").at(-1)?.content ?? "";
  return typeof content === "string" ? content : content.flatMap((block) => (block.type === "text" ? [block.text] : [])).join("\n");
};

const choosePlanningModel = async (request, ctx) => {
  const previous = request.previous?.model;
  if (previous?.provider === PROVIDER && (previous.id === SOL || previous.id === TERRA)) return previous.id;
  const classifier = ctx.modelRegistry.findOfType("classifier", "typesafe", "jev-latest");
  if (!classifier) return TERRA;
  const result = await ctx.modelRegistry.classify(
    classifier,
    {
      state: { prompt: lastUserText(request.messages) },
      questions: { complexity: { type: "choice", instructions: "How demanding is the work?",
        criteria: { standard: "Ordinary work", complex: "Hard work" } } },
    },
    { signal: request.signal },
  );
  const answer = result.stopReason === "stop" ? result.answers.complexity : undefined;
  return answer?.type === "choice" && (answer.probabilities.complex ?? 0) >= 0.5 ? SOL : TERRA;
};

export default function (pixy) {
  pixy.registerVirtualModel({
    provider: "jev",
    id: "auto",
    name: "Auto (Jev)",
    thinkingLevels: ["low", "medium", "high", "xhigh"],
    contextWindow: 272000,
    maxTokens: 128000,
    async route(request, ctx) {
      if (request.reason === "direct") return routeTo(request, ctx, LUNA);
      if (!request.state) {
        const model = await choosePlanningModel(request, ctx);
        return routeTo(request, ctx, model, { phase: "planning", model });
      }
      return routeTo(request, ctx, request.state.model);
    },
  });
}
"#;

#[tokio::test]
async fn virtual_model_routes_with_the_real_registry_and_a_registered_classifier() {
    let (_dir, catalog) = write_temp(
        "catalog.ts",
        &CATALOG_EXTENSION.replace("$AI_MODULE", EXTENSION_AI_MODULE),
    );
    let (_router_dir, router) = write_temp("router.ts", ROUTER_EXTENSION);
    let result = load_extensions(&[catalog, router], Path::new("/work"), &environment());
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let virtual_models = Arc::new(Mutex::new(Vec::new()));
    let sink = virtual_models.clone();
    use pixy_core::core::{
        auth_storage::{AuthStorage, AuthStorageContext},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    };
    let runtime = ModelRuntime::create(
        &environment(),
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    result
        .runner
        .bind_core(CoreBindings {
            model_runtime: Some(Arc::new(Mutex::new(runtime))),
            providers: ProviderActions {
                register_virtual_model: Some(Arc::new(move |model| {
                    sink.lock().push(model);
                    Ok(())
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let definition = virtual_models.lock()[0].clone();
    let complex = (definition.route)((
        route_request("please refactor the module"),
        result.runner.create_context(),
    ))
    .await
    .unwrap();
    assert_eq!(complex.selection.model.id, "gpt-5.6-sol");
    assert_eq!(
        complex.state,
        Some(json!({ "phase": "planning", "model": "gpt-5.6-sol" }))
    );
    let standard = (definition.route)((
        route_request("what time is it"),
        result.runner.create_context(),
    ))
    .await
    .unwrap();
    assert_eq!(standard.selection.model.id, "gpt-5.6-terra");
}

#[tokio::test]
async fn model_registry_completes_classifies_and_resolves_auth() {
    let (_dir, catalog) = write_temp(
        "catalog.ts",
        &CATALOG_EXTENSION.replace("$AI_MODULE", EXTENSION_AI_MODULE),
    );
    let result = load(&catalog);
    registry_runtime(&result.runner).await;
    let ui = NoteUi::new(Vec::new());
    result
        .runner
        .set_ui_context(Some(ui.clone()), ExtensionMode::Rpc);
    run_command(&result, "probe").await;
    let probe: Value = serde_json::from_str(&ui.notes.lock()[0]).unwrap();
    assert_eq!(probe["text"], "gpt-5.6-sol:codex-key:1");
    assert_eq!(probe["auth"], json!({ "ok": true, "apiKey": "codex-key" }));
    assert_eq!(probe["key"], "codex-key");
    assert_eq!(probe["status"], true);
    assert_eq!(probe["name"], "typesafe");
    assert_eq!(probe["classifier"], "jev-latest");
    assert_eq!(probe["none"], true);
}

#[tokio::test]
async fn provider_images_classifiers_models_refresh_and_oauth_modification() {
    use pixy_ai::{
        auth::types::Credential,
        types::{ImageModel, ImagesContext, ImagesOptions},
    };
    use pixy_core::core::{
        auth_storage::{AuthStorage, AuthStorageContext},
        model_runtime::{
            CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ModelsRefreshOptions,
        },
    };
    let (_dir, path) = write_temp(
        "refresh.ts",
        r#"const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
const chat = (id, name) => ({ id, name, reasoning: false, input: ["text"], cost, contextWindow: 10, maxTokens: 10 });
export default function (pixy) {
  pixy.registerProvider("fresh", {
    baseUrl: "https://fresh.test", api: "openai-completions",
    models: [chat("old", "Old")],
    async refreshModels(context) {
      return [chat("new", "New " + context.credential?.access)];
    },
    images: { "image-test": { async generateImages(model, context) {
      return { api: model.api, provider: model.provider, model: model.id,
        output: [{ type: "text", text: "drew " + context.input.length }], stopReason: "stop", timestamp: 1 };
    } } },
    models2: undefined,
    oauth: {
      name: "Fresh",
      login: async () => ({ refresh: "r", access: "a", expires: 1 }),
      refreshToken: async (credentials) => credentials,
      getApiKey: (credentials) => credentials.access,
      modifyModels: (models, credentials) => models.map((model) => ({ ...model, name: model.name + " @" + credentials.access })),
    },
  });
}"#,
    );
    let result = load(&path);
    let credential: Credential = serde_json::from_value(
        json!({ "type": "oauth", "refresh": "r", "access": "tok", "expires": 4102444800000.0 }),
    )
    .unwrap();
    let runtime = ModelRuntime::create(
        &environment(),
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory(
                    [("fresh".to_owned(), credential)],
                    AuthStorageContext::empty(),
                )
                .unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let runtime = Arc::new(Mutex::new(runtime));
    result
        .runner
        .bind_core(CoreBindings {
            model_runtime: Some(runtime.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let ctx = result.runner.create_context();
    let names = |ctx: &ExtensionContext| {
        ctx.with_model_registry(|registry| {
            registry
                .get_all()
                .iter()
                .map(|model| (model.id.clone(), model.name.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap()
    };
    assert_eq!(names(&ctx), [("old".to_owned(), "Old".to_owned())]);
    let spare = ModelRuntime::create(
        &environment(),
        CreateModelRuntimeOptions {
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut taken = std::mem::replace(&mut *runtime.lock(), spare);
    taken
        .refresh(ModelsRefreshOptions::default())
        .await
        .unwrap();
    let image_provider = taken.get_provider("fresh").unwrap().images.clone().unwrap();
    *runtime.lock() = taken;
    assert_eq!(names(&ctx), [("new".to_owned(), "New tok @tok".to_owned())]);

    let image_model: ImageModel = serde_json::from_value(json!({
        "type": "image", "id": "pic", "name": "Pic", "api": "image-test", "provider": "fresh",
        "baseUrl": "https://fresh.test", "input": ["text"], "output": ["image"],
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }
    }))
    .unwrap();
    let drawn = image_provider
        .generate_images(
            Arc::new(image_model),
            ImagesContext::default(),
            ImagesOptions::default(),
        )
        .await;
    assert_eq!(
        serde_json::to_value(&drawn.output).unwrap()[0]["text"],
        "drew 0"
    );
}

#[tokio::test]
async fn unregistering_a_provider_does_not_block_on_another_providers_model_hook() {
    use pixy_ai::auth::types::Credential;
    use pixy_core::core::{
        auth_storage::{AuthStorage, AuthStorageContext},
        model_runtime::{
            CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ModelsRefreshOptions,
        },
    };
    let (_dir, path) = write_temp(
        "modify.ts",
        r#"const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
const chat = (id, name) => ({ id, name, reasoning: false, input: ["text"], cost, contextWindow: 10, maxTokens: 10 });
export default function (pixy) {
  pixy.registerProvider("fresh", {
    baseUrl: "https://fresh.test", api: "openai-completions",
    models: [chat("old", "Old")],
    async refreshModels() { return [chat("new", "New")]; },
    oauth: {
      name: "Fresh",
      login: async () => ({ refresh: "r", access: "a", expires: 1 }),
      refreshToken: async (credentials) => credentials,
      getApiKey: (credentials) => credentials.access,
      modifyModels: (models, credentials) => models.map((model) => ({ ...model, name: model.name + " @" + credentials.access })),
    },
  });
  pixy.registerProvider("other", { baseUrl: "https://other.test", api: "openai-completions", models: [chat("o", "Other")] });
  pixy.registerCommand("drop", { handler: async () => { pixy.unregisterProvider("other"); } });
}"#,
    );
    let result = load(&path);
    let credential: Credential = serde_json::from_value(
        json!({ "type": "oauth", "refresh": "r", "access": "tok", "expires": 4102444800000.0 }),
    )
    .unwrap();
    let runtime = ModelRuntime::create(
        &environment(),
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory(
                    [("fresh".to_owned(), credential)],
                    AuthStorageContext::empty(),
                )
                .unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let runtime = Arc::new(Mutex::new(runtime));
    result
        .runner
        .bind_core(CoreBindings {
            model_runtime: Some(runtime.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let spare = ModelRuntime::create(
        &environment(),
        CreateModelRuntimeOptions {
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut taken = std::mem::replace(&mut *runtime.lock(), spare);
    taken
        .refresh(ModelsRefreshOptions::default())
        .await
        .unwrap();
    *runtime.lock() = taken;
    let names = || -> Vec<String> {
        let mut names: Vec<String> = runtime
            .lock()
            .get_models(None)
            .iter()
            .map(|model| model.name.clone())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(), ["New @tok", "Other"]);

    let started = std::time::Instant::now();
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        run_command(&result, "drop"),
    )
    .await
    .expect("unregistering blocked on the other provider's modifyModels hook");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while names() != ["New @tok"] && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(names(), ["New @tok"]);
}

#[tokio::test]
async fn published_models_are_stored_and_restored_in_a_new_session() {
    use pixy_core::core::{
        auth_storage::{AuthStorage, AuthStorageContext},
        model_runtime::{
            CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ModelsRefreshOptions,
        },
        models_store::{InMemoryCodingAgentModelsStore, ModelsStore},
    };
    let source = |refresh: &str| {
        format!(
            r#"const cost = {{ input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }};
const chat = (id, name) => ({{ id, name, reasoning: false, input: ["text"], cost, contextWindow: 10, maxTokens: 10 }});
export default function (pixy) {{
  pixy.registerProvider("remote", {{
    baseUrl: "https://remote.test", api: "openai-completions",
    models: [chat("builtin", "Builtin")],
    async refreshModels(context) {{ {refresh} }},
  }});
}}"#
        )
    };
    let store: Arc<dyn ModelsStore> = Arc::new(InMemoryCodingAgentModelsStore::default());
    let session = |plugin: String, store: Arc<dyn ModelsStore>| async move {
        let (dir, path) = write_temp("remote.ts", &plugin);
        let result = load(&path);
        let runtime = ModelRuntime::create(
            &environment(),
            CreateModelRuntimeOptions {
                credentials: Some(Arc::new(
                    AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
                )),
                models_path: ModelsPath::Disabled,
                builtin_models: Some(Vec::new()),
                models_store: Some(store),
                allow_model_network: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let runtime = Arc::new(Mutex::new(runtime));
        result
            .runner
            .bind_core(CoreBindings {
                model_runtime: Some(runtime.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut taken = {
            let spare = ModelRuntime::create(
                &environment(),
                CreateModelRuntimeOptions {
                    models_path: ModelsPath::Disabled,
                    builtin_models: Some(Vec::new()),
                    allow_model_network: false,
                    credentials: Some(Arc::new(
                        AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
                    )),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            std::mem::replace(&mut *runtime.lock(), spare)
        };
        let refreshed = taken.refresh(ModelsRefreshOptions::default()).await;
        *runtime.lock() = taken;
        let names: Vec<String> = runtime
            .lock()
            .get_models(None)
            .iter()
            .map(|model| model.name.clone())
            .collect();
        drop(dir);
        (refreshed.is_ok(), names)
    };
    let first = session(
        source(
            r#"const models = [chat("live", "Live")];
    const stored = await context.publish(models);
    return stored === true ? models : [];"#,
        ),
        store.clone(),
    )
    .await;
    assert_eq!(first, (true, vec!["Live".to_owned()]));

    let offline = session(source(r#"throw new Error("offline");"#), store.clone()).await;
    assert_eq!(offline, (true, vec!["Live".to_owned()]));

    let empty: Arc<dyn ModelsStore> = Arc::new(InMemoryCodingAgentModelsStore::default());
    let nothing_stored = session(source(r#"throw new Error("offline");"#), empty).await;
    assert!(!nothing_stored.0);
}

#[tokio::test]
async fn rebinding_replays_unregistrations_in_order() {
    let (_dir, path) = write_temp(
        "replay.ts",
        r#"const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
const config = { baseUrl: "https://x.test", apiKey: "k", api: "openai-completions",
  models: [{ id: "m", name: "M", reasoning: false, input: ["text"], cost, contextWindow: 10, maxTokens: 10 }] };
export default function (pixy) {
  pixy.registerProvider("gone", config);
  pixy.registerProvider("kept", config);
  pixy.unregisterProvider("gone");
  pixy.registerMcpServer("old", { url: "https://mcp.test/old" });
  pixy.registerMcpServer("new", { url: "https://mcp.test/new" });
  pixy.unregisterMcpServer("old");
  const off = pixy.on("input", () => ({ action: "handled" }));
  off();
}"#,
    );
    let env = environment();
    let factory = extension_factory(path, env.clone());
    let mut names = Vec::new();
    for _ in 0..2 {
        let runner = ExtensionRunner::new(env.clone());
        let load = factory.clone();
        runner
            .register_extension("replay", move |api| load(api))
            .unwrap();
        let providers = bind_providers(&runner).await;
        names.push((
            providers
                .registered
                .lock()
                .iter()
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>(),
            runner
                .get_mcp_servers()
                .iter()
                .map(|server| server.name.clone())
                .collect::<Vec<_>>(),
            runner.has_handlers::<InputEvent>(),
        ));
    }
    assert_eq!(names[0], names[1]);
    assert_eq!(
        names[1],
        (vec!["kept".to_owned()], vec!["new".to_owned()], false)
    );
}

#[tokio::test]
async fn rebinding_discards_the_previous_sessions_live_system_prompt_options() {
    let (_dir, path) = write_temp(
        "prompt-options.ts",
        r#"
let previous;
export default function (pixy) {
  pixy.registerCommand("options", {
    handler: (args, ctx) => {
      if (args === "remember") {
        previous = ctx.getSystemPromptOptions();
      } else {
        if (previous === undefined) throw new Error("The plugin did not rebind");
        previous.appendSystemPrompt = "old session";
        const current = ctx.getSystemPromptOptions();
        if (current === previous || current.appendSystemPrompt !== "new session") {
          throw new Error("The previous session's options survived rebind");
        }
      }
    },
  });
}
"#,
    );
    let env = environment();
    let factory = extension_factory(path, env.clone());
    let new_writes = Arc::new(Mutex::new(Vec::new()));
    for (command, append) in [("remember", "first session"), ("compare", "new session")] {
        let runner = ExtensionRunner::new(env.clone());
        let load = factory.clone();
        runner
            .register_extension("prompt-options", move |api| load(api))
            .unwrap();
        let writes = new_writes.clone();
        runner
            .bind_core(CoreBindings {
                context: ExtensionContextActions {
                    get_system_prompt_options: Some(Arc::new(move || {
                        let mut options = SystemPromptOptions::for_cwd(PathBuf::from("/work"));
                        options.append_system_prompt = append.into();
                        options
                    })),
                    set_system_prompt_options: Some(Arc::new(move |options| {
                        writes.lock().push(options)
                    })),
                    ..Default::default()
                },
                ..Default::default()
            })
            .await
            .unwrap();
        let handler = runner
            .get_command("options")
            .unwrap()
            .command
            .options
            .handler;
        let ctx = ExtensionCommandContext {
            session: runner.create_context(),
        };
        handler((command.into(), ctx)).await.unwrap();
    }
    assert!(new_writes.lock().is_empty());
}

#[tokio::test]
async fn retries_failed_system_prompt_option_updates_without_losing_edits() {
    use pixy_ext_host::{BridgeReply, HostOptions, JsHost, Limits};
    use pixy_identity::{
        EXTENSION_BRIDGE_REGISTER_COMMAND, EXTENSION_BRIDGE_REGISTER_COMPONENT_HOST,
    };

    let (_dir, path) = write_temp(
        "retry-options.js",
        r#"
export default function (pixy) {
  pixy.registerCommand("options", {
    handler: (args, ctx) => {
      const options = ctx.getSystemPromptOptions();
      if (args === "edit") {
        options.appendSystemPrompt = "edited";
      }
      return ctx.getSystemPromptOptions().appendSystemPrompt;
    },
  });
}
"#,
    );
    let attempts = Arc::new(Mutex::new(Vec::<Value>::new()));
    let command = Arc::new(Mutex::new(None));
    let recorded = attempts.clone();
    let registered = command.clone();
    let runtime = tokio::runtime::Handle::current();
    let source = include_str!("../../src/core/extensions/js/api.js");
    let names = json!({
        "tags": {
            "registerCommand": EXTENSION_BRIDGE_REGISTER_COMMAND,
            "registerComponentHost": EXTENSION_BRIDGE_REGISTER_COMPONENT_HOST,
        },
    });
    let host = JsHost::start(HostOptions {
        limits: Limits::default(),
        bootstrap: format!("((host, global) => {source}(host, global, {names}))"),
        modules: Vec::new(),
        bridge: Arc::new(move |name, _, arg| {
            BridgeReply::Ready(match name {
                "systemPrompt.registerReset" | EXTENSION_BRIDGE_REGISTER_COMPONENT_HOST => {
                    Ok(Value::Null)
                }
                EXTENSION_BRIDGE_REGISTER_COMMAND => {
                    *registered.lock() = arg["handler"].as_u64();
                    Ok(Value::Null)
                }
                "ctx.systemPromptOptions" => {
                    let attempts = recorded.lock();
                    Ok(if attempts.len() >= 3 {
                        attempts[2].clone()
                    } else {
                        json!({ "appendSystemPrompt": "original" })
                    })
                }
                "ctx.setSystemPromptOptions" => {
                    let mut attempts = recorded.lock();
                    attempts.push(arg);
                    if attempts.len() <= 2 {
                        Err("temporary failure".into())
                    } else {
                        Ok(Value::Null)
                    }
                }
                _ => Err(format!("unexpected bridge call {name}")),
            })
        }),
        spawn: Arc::new(move |future| {
            runtime.spawn(future);
        }),
        enter: None,
    })
    .unwrap();
    host.load(&path).unwrap();
    let handler = command.lock().unwrap();
    for (scope, args) in [(1, "edit"), (2, "read")] {
        host.invoke(handler, scope, &json!({ "args": args }))
            .await
            .unwrap();
    }
    assert_eq!(
        *attempts.lock(),
        vec![json!({ "appendSystemPrompt": "edited" }); 3]
    );
}

struct PayloadHooks {
    responses: Mutex<Vec<u16>>,
    events: Mutex<Vec<Value>>,
}

impl pixy_ai::types::StreamHooks for PayloadHooks {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), pixy_ai::types::StreamError>> {
        async move {
            payload["replaced"] = json!(true);
            Ok(())
        }
        .boxed()
    }

    fn on_response<'a>(
        &'a self,
        response: &'a pixy_ai::utils::http::HttpResponseInfo,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), pixy_ai::types::StreamError>> {
        self.responses.lock().push(response.status);
        async { Ok(()) }.boxed()
    }

    fn on_provider_stream_event<'a>(
        &'a self,
        event: &'a Value,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), pixy_ai::types::StreamError>> {
        self.events.lock().push(event.clone());
        async { Ok(()) }.boxed()
    }
}

#[tokio::test]
async fn extension_streams_receive_the_payload_response_and_event_hooks() {
    let (_dir, path) = write_temp(
        "hooks.ts",
        &r#"import { AssistantMessageEventStream } from "$AI_MODULE";
export default function (pixy) {
  pixy.registerProvider("hooked", { baseUrl: "https://x.test", apiKey: "k", api: "hooked-api",
    models: [{ id: "m", name: "M", reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 10, maxTokens: 10 }],
    streamSimple(model, context, options) {
      const stream = new AssistantMessageEventStream();
      (async () => {
        const payload = (await options.onPayload({ prompt: "p" }, model)) ?? { prompt: "p" };
        await options.onResponse({ status: 201, headers: { a: "b" } }, model);
        await options.onProviderStreamEvent({ chunk: 1 }, model);
        stream.push({ type: "done", reason: "stop", message: {
          role: "assistant", content: [{ type: "text", text: JSON.stringify(payload) }],
          api: model.api, provider: model.provider, model: model.id,
          usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
            cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
          stopReason: "stop", timestamp: 1 } });
      })();
      return stream;
    } });
}"#
        .replace("$AI_MODULE", EXTENSION_AI_MODULE),
    );
    let result = load(&path);
    let providers = bind_providers(&result.runner).await;
    let stream = providers.registered.lock()[0]
        .1
        .stream_simple
        .clone()
        .unwrap();
    let hooks = Arc::new(PayloadHooks {
        responses: Mutex::default(),
        events: Mutex::default(),
    });
    let mut options = SimpleStreamOptions::default();
    options.stream.hooks = Some(hooks.clone());
    let mut model = model_json();
    model["api"] = json!("hooked-api");
    let model: Model = serde_json::from_value(model).unwrap();
    let mut events = stream(Arc::new(model), TranscriptContext::default(), options).unwrap();
    let mut last = None;
    while let Some(event) = events.next().await {
        last = Some(event);
    }
    let Some(AssistantMessageEvent::Done { message, .. }) = last else {
        panic!("expected done");
    };
    message.read(|message| {
        assert_eq!(
            serde_json::to_value(&message.content).unwrap()[0]["text"],
            r#"{"prompt":"p","replaced":true}"#
        );
    });
    assert_eq!(*hooks.responses.lock(), [201]);
    assert_eq!(*hooks.events.lock(), [json!({ "chunk": 1 })]);
}

#[tokio::test]
async fn tool_renderers_chain_through_next_within_and_across_extensions() {
    let (_a, first) = write_temp(
        "first.ts",
        r#"const Text = (text) => ({ render: () => [text], invalidate() {} });
export default function (pixy) {
  pixy.registerToolRenderer((name, next) => {
    const previous = next();
    return name === "echo" ? { renderCall: (args, theme, ctx) => Text("B>" + previous.renderCall(args, theme, ctx).render(30)[0].trim()) } : previous;
  });
  pixy.registerToolRenderer((name, next) => {
    const previous = next();
    return name === "echo" ? { renderCall: (args, theme, ctx) => Text("C>" + previous.renderCall(args, theme, ctx).render(30)[0].trim()) } : previous;
  });
}"#,
    );
    let (_b, second) = write_temp(
        "second.ts",
        r#"const Text = (text) => ({ render: () => [text], invalidate() {} });
export default function (pixy) {
  pixy.registerToolRenderer((name) => name === "echo" ? { renderCall: (args) => Text("A:" + args.value) } : undefined);
}"#,
    );
    let result = load_extensions(&[first, second], Path::new("/work"), &environment());
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    bind_providers(&result.runner).await;
    let renderers = result
        .runner
        .resolve_tool_renderers("echo", || None)
        .unwrap();
    let component =
        renderers.render_call.unwrap()(&json!({ "value": "x" }), &ToolRenderContext::default());
    assert_eq!(component_lines(&component, 30)[0].trim(), "B>C>A:x");
    assert!(
        result
            .runner
            .resolve_tool_renderers("other", || None)
            .is_none()
    );
}
