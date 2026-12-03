use std::{fs, sync::Arc, time::Duration};

use parking_lot::Mutex;
use pixy_ai::{
    auth::types::{AuthOperationOptions, Credential},
    providers::faux::{FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message},
};
use pixy_core::core::{
    auth_storage::{AuthStorage, AuthStorageContext},
    extensions::CoreBindings,
    model_runtime::{
        CreateModelRuntimeOptions, ModelRuntime, ModelsPath, SharedRefreshOptions, logout_shared,
        refresh_shared,
    },
    models_store::{InMemoryCodingAgentModelsStore, ModelsStore},
    resource_loader::{
        DefaultResourceLoader, DefaultResourceLoaderOptions, ResourceLoader,
        ResourceLoaderReloadOptions,
    },
    settings_manager::{Settings, SettingsManager, SettingsManagerCreateOptions},
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::{
    plugin_support::{Plugins, tool_details},
    session_support::{HarnessOptions, create_harness, factory},
    suite_support::prompt,
};

fn text_response() -> FauxResponseStep {
    FauxResponseStep::Message(Box::new(faux_assistant_message(
        "custom provider response",
        FauxAssistantMessageOptions::default(),
    )))
}

async fn stream_through_registry(method: &str) {
    let plugins = Plugins::new();
    let out = plugins.cwd().join("stream-out.json");
    let source = r#"
export default function (pi) {
  pi.registerCommand("stream-custom", {
    description: "Stream a response from the custom provider",
    handler: async (_args, ctx) => {
      const model = ctx.modelRegistry.find(ctx.model.provider, ctx.model.id);
      const stream = ctx.modelRegistry.METHOD(model, {
        messages: [{ role: "user", content: "Hello", timestamp: 1 }],
      });
      let text = "";
      for await (const event of stream) {
        if (event.type === "text_delta") text += event.delta;
      }
      const result = await stream.result();
      await pi.fs.writeFile(OUT, JSON.stringify({ text, stopReason: result.stopReason, content: result.content }));
    },
  });
}
"#
    .replace("METHOD", method)
    .replace("OUT", &json!(out.to_string_lossy()).to_string());
    let path = plugins.write("stream.ts", &source);
    let loaded = pixy_core::core::extensions::extension_factory(path, plugins.environment());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| loaded(api))],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![text_response()]);

    prompt(&harness, "/stream-custom").await;

    let seen: serde_json::Value = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
    assert_eq!(seen["text"], "custom provider response");
    assert_eq!(seen["stopReason"], "stop");
    assert_eq!(
        seen["content"],
        json!([{ "type": "text", "text": "custom provider response" }])
    );
}

#[tokio::test]
async fn allows_an_extension_command_to_use_ctx_model_registry_stream() {
    stream_through_registry("stream").await;
}

#[tokio::test]
async fn allows_an_extension_command_to_use_ctx_model_registry_stream_simple() {
    stream_through_registry("streamSimple").await;
}

#[tokio::test]
async fn allows_extension_commands_to_inspect_live_system_prompt_options() {
    let plugins = Plugins::new();
    let out = plugins.cwd().join("options-out.jsonl");
    let source = r#"
let first;
export default function (pi) {
  pi.registerCommand("inspect-options", {
    description: "Inspect system prompt options",
    handler: async (_args, ctx) => {
      const options = ctx.getSystemPromptOptions();
      first ??= options;
      const seen = {
        same: first === options,
        cwd: options.cwd,
        selected: [...options.selectedTools],
      };
      options.selectedTools.push("mutated_tool");
      await pi.fs.writeFile(OUT, JSON.stringify(seen) + "\n", { flag: "a" });
    },
  });
}
"#
    .replace("OUT", &json!(out.to_string_lossy()).to_string());
    let path = plugins.write("options.ts", &source);
    let loaded = pixy_core::core::extensions::extension_factory(path, plugins.environment());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| loaded(api))],
        uses_default_tools: true,
        ..Default::default()
    })
    .await;

    prompt(&harness, "/inspect-options").await;
    prompt(&harness, "/inspect-options").await;

    let text = fs::read_to_string(out).unwrap();
    let seen: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(seen.len(), 2);
    assert!(seen[0]["cwd"].as_str().unwrap().ends_with("project"));
    assert!(
        seen[0]["selected"]
            .as_array()
            .unwrap()
            .contains(&json!("read"))
    );
    assert_eq!(seen[1]["same"], true);
    assert!(
        seen[1]["selected"]
            .as_array()
            .unwrap()
            .contains(&json!("mutated_tool"))
    );
}

const COUNTING: &str = r#"
globalThis.moduleLoads = (globalThis.moduleLoads ?? 0) + 1;
export default function (pi) {
  pi.registerTool({
    name: "count",
    label: "count",
    description: "count",
    parameters: { type: "object", properties: {} },
    execute: async () => ({ content: [], details: { moduleLoads: globalThis.moduleLoads } }),
  });
}
"#;

#[tokio::test]
async fn does_not_cache_direct_load_extensions_calls() {
    let plugins = Plugins::new();
    let path = plugins.write("counting.ts", COUNTING);

    let first = plugins.load_paths(std::slice::from_ref(&path));
    let second = plugins.load_paths(std::slice::from_ref(&path));

    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(
        tool_details(&first, "count", json!({})).await["moduleLoads"],
        1
    );
    assert_eq!(
        tool_details(&second, "count", json!({})).await["moduleLoads"],
        1
    );
}

#[tokio::test]
async fn clears_the_cache_on_resource_loader_reload() {
    let plugins = Plugins::new();
    let environment = plugins.environment();
    let agent_dir = plugins.cwd().parent().unwrap().join("agent");
    fs::create_dir_all(agent_dir.join("extensions")).unwrap();
    fs::write(agent_dir.join("extensions").join("counting.ts"), COUNTING).unwrap();
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        Settings::default(),
        SettingsManagerCreateOptions::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &environment,
        &plugins.cwd(),
        &agent_dir,
        settings,
        DefaultResourceLoaderOptions {
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            no_context_files: true,
            ..Default::default()
        },
    );

    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
    let first = loader.get_extensions().runner.clone();
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
    let second = loader.get_extensions().runner.clone();

    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(
        tool_details(&first, "count", json!({})).await["moduleLoads"],
        1
    );
    assert_eq!(
        tool_details(&second, "count", json!({})).await["moduleLoads"],
        1
    );
}

const CHAT_MODELS: &str = r#"const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
const chat = (id, name) => ({ id, name, reasoning: false, input: ["text"], cost, contextWindow: 1000, maxTokens: 100 });
"#;

async fn runtime_for(
    plugins: &Plugins,
    credentials: Vec<(String, Credential)>,
    store: Arc<dyn ModelsStore>,
    source: &str,
) -> Arc<Mutex<ModelRuntime>> {
    let runner = plugins.load(&[source]);
    let runtime = ModelRuntime::create(
        &plugins.environment(),
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory(credentials, AuthStorageContext::empty()).unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            models_store: Some(store),
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let runtime = Arc::new(Mutex::new(runtime));
    runner
        .bind_core(CoreBindings {
            model_runtime: Some(runtime.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    std::mem::forget(runner);
    runtime
}

fn refresh_options(allow_network: bool) -> SharedRefreshOptions {
    SharedRefreshOptions {
        providers: None,
        allow_network,
        force: true,
        signal: CancellationToken::new(),
        catalog_base_url: None,
        catalog_fetcher: None,
    }
}

#[tokio::test]
async fn publishes_refresh_models_results_without_forcing_models_store_persistence() {
    let plugins = Plugins::new();
    let store: Arc<dyn ModelsStore> = Arc::new(InMemoryCodingAgentModelsStore::default());
    let source = format!(
        r#"{CHAT_MODELS}
export default function (pi) {{
  pi.registerProvider("extension-dynamic", {{
    baseUrl: "http://localhost:8080/v1",
    apiKey: "local",
    api: "openai-completions",
    refreshModels: async () => [chat("live", "live")],
  }});
}}"#
    );
    let runtime = runtime_for(&plugins, Vec::new(), store.clone(), &source).await;

    refresh_shared(&runtime, refresh_options(false)).await;

    assert!(
        runtime
            .lock()
            .get_model("extension-dynamic", "live")
            .is_some()
    );
    assert!(
        store
            .read("extension-dynamic", AuthOperationOptions::default())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn applies_legacy_oauth_modify_models_after_async_credential_initialization() {
    let plugins = Plugins::new();
    let store: Arc<dyn ModelsStore> = Arc::new(InMemoryCodingAgentModelsStore::default());
    let source = format!(
        r#"{CHAT_MODELS}
export default function (pi) {{
  pi.registerProvider("extension-oauth", {{
    baseUrl: "https://example.test/v1",
    api: "openai-completions",
    models: [chat("base", "base")],
    oauth: {{
      name: "Extension OAuth",
      login: async () => {{ throw new Error("not used"); }},
      refreshToken: async (credential) => credential,
      getApiKey: (credential) => credential.access,
      modifyModels: (models, credential) =>
        credential.access === "access" ? [...models, {{ ...models[0], id: "credential-model", name: "credential-model" }}] : models,
    }},
  }});
}}"#
    );
    let credential: Credential = serde_json::from_value(json!({
        "type": "oauth", "refresh": "refresh", "access": "access", "expires": 4102444800000.0
    }))
    .unwrap();
    let runtime = runtime_for(
        &plugins,
        vec![("extension-oauth".to_owned(), credential)],
        store,
        &source,
    )
    .await;

    refresh_shared(&runtime, refresh_options(false)).await;
    assert!(
        runtime
            .lock()
            .get_model("extension-oauth", "base")
            .is_some()
    );
    assert!(
        runtime
            .lock()
            .get_model("extension-oauth", "credential-model")
            .is_some()
    );

    logout_shared(&runtime, "extension-oauth", &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        runtime
            .lock()
            .get_model("extension-oauth", "credential-model")
            .is_none()
    );
}

const PACED_STREAM: &str = r#"
export default function (pi) {
  pi.registerCommand("paced", {
    description: "Stream a paced response",
    handler: async (_args, ctx) => {
      const model = ctx.modelRegistry.find(ctx.model.provider, ctx.model.id);
      const started = Date.now();
      const stream = ctx.modelRegistry.stream(model, {
        messages: [{ role: "user", content: "Hello", timestamp: 1 }],
      });
      const seen = [];
      try {
        for await (const event of stream) {
          seen.push({ type: event.type, at: Date.now() - started });
          if (MODE !== "full" && event.type === "text_delta") break;
        }
      } catch (error) {
        seen.push({ type: "throw", message: String(error.message) });
      }
      let result = "none";
      if (MODE === "break") {
        try {
          const message = await stream.result();
          result = "resolved:" + message.stopReason + ":" + message.content.map((part) => part.text ?? "").join("");
        } catch (error) {
          result = "rejected:" + String(error.message);
        }
      }
      await pi.fs.writeFile(OUT, JSON.stringify({ seen, result }));
    },
  });
}
"#;

async fn paced_run(mode: &str) -> (serde_json::Value, Vec<pixy_ai::types::SimpleStreamOptions>) {
    let plugins = Plugins::new();
    let out = plugins.cwd().join("paced-out.json");
    let source = PACED_STREAM
        .replace("MODE", &json!(mode).to_string())
        .replace("OUT", &json!(out.to_string_lossy()).to_string());
    let path = plugins.write("paced.ts", &source);
    let loaded = pixy_core::core::extensions::extension_factory(path, plugins.environment());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| loaded(api))],
        tokens_per_second: Some(10.0),
        ..Default::default()
    })
    .await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        recorded.lock().push(request.options.clone());
        Box::pin(async move {
            Ok(faux_assistant_message(
                PACED_TEXT,
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))]);

    prompt(&harness, "/paced").await;

    let seen = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
    let options = requests.lock().clone();
    (seen, options)
}

#[tokio::test]
async fn delivers_model_registry_stream_events_as_they_are_produced() {
    let (seen, _) = paced_run("full").await;

    let events = seen["seen"].as_array().unwrap();
    let first_delta = events
        .iter()
        .find(|event| event["type"] == "text_delta")
        .unwrap()["at"]
        .as_u64()
        .unwrap();
    let last = events.last().unwrap()["at"].as_u64().unwrap();
    assert!(
        last >= first_delta + 600,
        "events arrived together: first delta at {first_delta}ms, last at {last}ms"
    );
}

const PACED_TEXT: &str = "a long paced response that arrives in many small chunks over time";

#[tokio::test]
async fn keeps_the_model_stream_running_when_the_plugin_stops_iterating() {
    let (seen, requests) = paced_run("break").await;

    assert_eq!(requests.len(), 1);
    assert_eq!(seen["result"], format!("resolved:stop:{PACED_TEXT}"));
    let events = seen["seen"].as_array().unwrap();
    assert_eq!(events.last().unwrap()["type"], "text_delta");
}

const SIGNAL_STREAM: &str = r#"
import { Type } from "typebox";
export default function (pi) {
  pi.registerTool({
    name: "streamer",
    label: "Streamer",
    description: "Streams a model response until aborted",
    parameters: Type.Object({}),
    async execute(_id, _params, signal, _update, ctx) {
      const model = ctx.modelRegistry.find(ctx.model.provider, ctx.model.id);
      const stream = ctx.modelRegistry.stream(
        model,
        { messages: [{ role: "user", content: "Hello", timestamp: 1 }] },
        { signal },
      );
      try {
        await stream.result();
      } catch {}
      return { content: [{ type: "text", text: "streamed" }] };
    },
  });
}
"#;

#[tokio::test]
async fn cancels_the_model_stream_when_the_plugin_signal_aborts() {
    let plugins = Plugins::new();
    let path = plugins.write("signal-stream.ts", SIGNAL_STREAM);
    let loaded = pixy_core::core::extensions::extension_factory(path, plugins.environment());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| loaded(api))],
        tokens_per_second: Some(10.0),
        ..Default::default()
    })
    .await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    harness.set_responses(vec![
        crate::suite_support::tool_calls(vec![("streamer", json!({}))]),
        FauxResponseStep::Factory(Arc::new(move |request| {
            recorded.lock().push(request.options.clone());
            Box::pin(async move {
                Ok(faux_assistant_message(
                    PACED_TEXT,
                    FauxAssistantMessageOptions::default(),
                ))
            })
        })),
        text_response(),
    ]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move {
        session
            .prompt(
                "go",
                pixy_core::core::agent_session::PromptOptions::default(),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while requests.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the plugin never started the model stream");
    let signal = requests.lock()[0].stream.signal.clone().unwrap();
    assert!(!signal.is_cancelled());
    harness.session.abort().await;
    tokio::time::timeout(Duration::from_secs(5), signal.cancelled())
        .await
        .expect("the provider request was not cancelled");
    let _ = run.await;
}

#[tokio::test]
async fn releases_an_abandoned_model_stream_when_the_handler_ends() {
    let (seen, requests) = paced_run("abandon").await;

    assert_eq!(requests.len(), 1);
    assert_eq!(seen["result"], "none");
    let signal = requests[0].stream.signal.clone().unwrap();
    tokio::time::timeout(Duration::from_secs(5), signal.cancelled())
        .await
        .expect("the abandoned model stream was not released");
}

#[tokio::test]
async fn applies_in_place_system_prompt_option_edits_to_the_next_turn() {
    let plugins = Plugins::new();
    let source = r#"
export default function (pi) {
  pi.registerCommand("edit-options", {
    description: "Edit system prompt options",
    handler: async (_args, ctx) => {
      ctx.getSystemPromptOptions().appendSystemPrompt = "PLUGIN-EDITED-MARKER";
    },
  });
}
"#;
    let path = plugins.write("edit.ts", source);
    let loaded = pixy_core::core::extensions::extension_factory(path, plugins.environment());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| loaded(api))],
        uses_default_tools: true,
        ..Default::default()
    })
    .await;
    let seen = Arc::new(Mutex::new(String::new()));
    let sink = seen.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        let resolved = pixy_ai::utils::transcript::resolve_transcript(request.context, false);
        if let Some(pixy_ai::types::Message::System(system)) = resolved.messages.first() {
            *sink.lock() = pixy_ai::utils::get_system_message_text(system);
        }
        Box::pin(async move {
            Ok(faux_assistant_message(
                "done",
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))]);

    prompt(&harness, "/edit-options").await;
    prompt(&harness, "hello").await;

    assert!(seen.lock().contains("PLUGIN-EDITED-MARKER"));
}
