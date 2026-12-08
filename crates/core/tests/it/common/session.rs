use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_agent::{
    Agent, AgentInitialState, AgentOptions,
    types::{AgentMessage, AgentToolResult, StreamFn},
};
use pixy_ai::{
    providers::faux::{
        FauxModelDefinition, FauxProviderHandle, FauxResponseStep, RegisterFauxProviderOptions,
        faux_provider,
    },
    types::{InputContent, Message, Model, TextContent, Tool},
};
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session::{AgentSession, AgentSessionConfig, AgentSessionEvent},
        extensions::{ExtensionAPI, ExtensionToolContext, ToolDefinition},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        provider_composer::ProviderConfigInput,
        resource_loader::ResourceLoaderReloadOptions,
        resource_loader::{DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension},
        sdk::runtime_stream_fn,
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager, SharedSession, share_session},
        settings_manager::{Settings, SettingsManager, SettingsManagerCreateOptions},
    },
};
use serde_json::{Value, json};
use tempfile::TempDir;

pub type Factory = Arc<dyn Fn(ExtensionAPI) -> Result<(), String> + Send + Sync>;

pub fn factory(
    run: impl Fn(ExtensionAPI) -> Result<(), String> + Send + Sync + 'static,
) -> Factory {
    Arc::new(run)
}

#[derive(Default)]
pub struct HarnessOptions {
    pub tools: Vec<ToolDefinition>,
    pub base_tools_override: Option<indexmap::IndexMap<String, ToolDefinition>>,
    pub extension_factories: Vec<Factory>,
    pub builtin_extension_factories: Vec<(String, Factory)>,
    pub initial_active_tool_names: Option<Vec<String>>,
    pub allowed_tool_names: Option<Vec<String>>,
    pub excluded_tool_names: Option<Vec<String>>,
    pub without_configured_auth: bool,
    pub without_initial_model: bool,
    pub models: Vec<FauxModelDefinition>,
    pub provider: Option<String>,
    pub settings: Option<Settings>,
    pub skill_dirs: Vec<PathBuf>,
    pub prompt_template_paths: Vec<PathBuf>,
    pub session_manager: Option<SharedSession>,
    pub uses_default_tools: bool,
    pub with_context_files: bool,
    pub tokens_per_second: Option<f64>,
}

pub struct Harness {
    pub session: AgentSession,
    pub session_manager: SharedSession,
    pub faux: FauxProviderHandle,
    pub events: Arc<Mutex<Vec<AgentSessionEvent>>>,
    pub root: PathBuf,
    _dir: TempDir,
}

impl Harness {
    pub fn set_responses(&self, responses: Vec<FauxResponseStep>) {
        self.faux.set_responses(responses);
    }

    pub fn pending_responses(&self) -> usize {
        self.faux.get_pending_response_count()
    }

    pub fn model(&self) -> Arc<Model> {
        self.faux.get_model(None).unwrap()
    }

    pub fn roles(&self) -> Vec<String> {
        self.session.messages().iter().map(role_of).collect()
    }

    pub fn event_names(&self) -> Vec<&'static str> {
        self.events.lock().iter().map(event_name).collect()
    }
}

pub fn role_of(message: &AgentMessage) -> String {
    serde_json::to_value(message).unwrap()["role"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub fn message_text(message: &AgentMessage) -> String {
    let value = serde_json::to_value(message).unwrap();
    match &value["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .map(|block| block["text"].as_str().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub fn llm_text(message: &Message) -> String {
    message_text(&AgentMessage::Llm(message.clone()))
}

pub fn event_name(event: &AgentSessionEvent) -> &'static str {
    match event {
        AgentSessionEvent::AgentStart => "agent_start",
        AgentSessionEvent::AgentEnd { .. } => "agent_end",
        AgentSessionEvent::TurnStart => "turn_start",
        AgentSessionEvent::TurnEnd { .. } => "turn_end",
        AgentSessionEvent::MessageStart { .. } => "message_start",
        AgentSessionEvent::MessageUpdate { .. } => "message_update",
        AgentSessionEvent::MessageEnd { .. } => "message_end",
        AgentSessionEvent::ToolExecutionStart { .. } => "tool_execution_start",
        AgentSessionEvent::ToolExecutionUpdate { .. } => "tool_execution_update",
        AgentSessionEvent::ToolExecutionEnd { .. } => "tool_execution_end",
        AgentSessionEvent::AgentSettled { .. } => "agent_settled",
        AgentSessionEvent::QueueUpdate { .. } => "queue_update",
        AgentSessionEvent::CompactionStart { .. } => "compaction_start",
        AgentSessionEvent::CompactionEnd { .. } => "compaction_end",
        AgentSessionEvent::AutoRetryStart { .. } => "auto_retry_start",
        AgentSessionEvent::AutoRetryEnd { .. } => "auto_retry_end",
        AgentSessionEvent::EntryAppended { .. } => "entry_appended",
        AgentSessionEvent::SessionInfoChanged { .. } => "session_info_changed",
        AgentSessionEvent::ThinkingLevelChanged { .. } => "thinking_level_changed",
        _ => "other",
    }
}

pub fn text_tool(
    name: &str,
    run: impl Fn(Value) -> BoxedToolFuture + Send + Sync + 'static,
) -> ToolDefinition {
    let run = Arc::new(run);
    ToolDefinition::new(
        Tool {
            name: name.to_owned(),
            description: format!("{name} tool"),
            parameters: json!({"type": "object", "properties": {}, "additionalProperties": true}),
            constrained_sampling: None,
        },
        name,
        Arc::new(
            move |(execution, _ctx): (pixy_agent::types::ToolExecution, ExtensionToolContext)| {
                run(execution.args)
            },
        ),
    )
}

pub type BoxedToolFuture = futures::future::BoxFuture<'static, Result<AgentToolResult, String>>;

pub fn text_result(text: impl Into<String>) -> AgentToolResult {
    AgentToolResult {
        content: Some(vec![InputContent::Text(TextContent::from(
            text.into().as_str(),
        ))]),
        details: Some(json!({})),
        ..Default::default()
    }
}

pub fn environment(temp: &Path) -> SessionEnvironment {
    crate::host_support::host_session_environment(temp.join("project"), temp)
        .with_executable_path(std::env::current_exe())
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

pub fn provider_config_for(faux: &FauxProviderHandle) -> ProviderConfigInput {
    let provider = faux.provider.clone();
    let models: Vec<_> = faux
        .models
        .iter()
        .map(|model| {
            serde_json::from_value(json!({
                "id": model.id, "name": model.name, "api": model.api,
                "reasoning": model.reasoning,
                "input": model.input,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": model.context_window, "maxTokens": model.max_tokens,
            }))
            .unwrap()
        })
        .collect();
    ProviderConfigInput {
        base_url: Some(faux.models[0].base_url.clone()),
        api: Some(faux.api.clone()),
        api_key: Some("faux-key".into()),
        models: Some(models),
        stream_simple: Some(Arc::new(move |model, context, options| {
            provider.stream_simple(model, context, options)
        })),
        ..Default::default()
    }
}

pub async fn create_harness(options: HarnessOptions) -> Harness {
    let dir = TempDir::new().unwrap();
    let temp = dir.path().to_owned();
    let cwd = temp.join("project");
    let agent_dir = temp.join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&agent_dir).unwrap();
    let environment = environment(&temp);

    let faux = faux_provider(RegisterFauxProviderOptions {
        models: options.models.clone(),
        provider: options.provider.clone(),
        tokens_per_second: options.tokens_per_second,
        ..Default::default()
    });
    faux.set_responses(Vec::new());
    let model = faux.get_model(None).unwrap();

    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(crate::support::storage([])),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    if !options.without_configured_auth {
        runtime
            .register_provider(&model.provider, provider_config_for(&faux))
            .unwrap();
        runtime.set_runtime_api_key(&model.provider, "faux-key".into());
    }
    let runtime = Arc::new(Mutex::new(runtime));

    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        options.settings.clone().unwrap_or_default(),
        SettingsManagerCreateOptions::default(),
    )));
    let session_manager = match options.session_manager.clone() {
        Some(manager) => manager,
        None => share_session(
            SessionManager::in_memory(&environment, NewSessionOptions::default(), Vec::new())
                .unwrap(),
        ),
    };

    let has_skills = !options.skill_dirs.is_empty();
    let has_templates = !options.prompt_template_paths.is_empty();
    let mut loader = DefaultResourceLoader::new(
        &environment,
        &cwd,
        &agent_dir,
        settings.clone(),
        DefaultResourceLoaderOptions {
            extension_factories: options
                .extension_factories
                .iter()
                .cloned()
                .map(InlineExtension::anonymous)
                .chain(
                    options
                        .builtin_extension_factories
                        .iter()
                        .cloned()
                        .map(|(name, factory)| InlineExtension::builtin(name, factory)),
                )
                .collect(),
            additional_skill_paths: options
                .skill_dirs
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            additional_prompt_template_paths: options
                .prompt_template_paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            no_skills: !has_skills,
            no_prompt_templates: !has_templates,
            no_themes: true,
            no_context_files: !options.with_context_files,
            ..Default::default()
        },
    );
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
    let runner = pixy_core::core::resource_loader::ResourceLoader::get_extensions(&loader)
        .runner
        .clone();

    let stream_fn: StreamFn = runtime_stream_fn(runtime.clone(), settings.clone(), runner);
    let agent = Agent::new(AgentOptions {
        initial_state: Some(Arc::new(AgentInitialState {
            model: (!options.without_initial_model).then_some(model),
            ..Default::default()
        })),
        stream_fn: Some(stream_fn),
        ..Default::default()
    })
    .unwrap();

    let mut config = AgentSessionConfig::new(
        agent,
        session_manager.clone(),
        settings,
        environment.clone(),
        runtime,
        Box::new(loader),
    );
    config.cwd = cwd;
    config.custom_tools = options.tools;
    config.base_tools_override = options.base_tools_override;
    config.uses_default_tools = options.uses_default_tools;
    config.initial_active_tool_names = if options.uses_default_tools {
        options.initial_active_tool_names
    } else {
        options.initial_active_tool_names.or(Some(Vec::new()))
    };
    config.allowed_tool_names = options.allowed_tool_names;
    config.excluded_tool_names = options.excluded_tool_names;
    let session = AgentSession::new(config).await.unwrap();

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let unsubscribe = session.subscribe(move |event| sink.lock().push(event.clone()));
    std::mem::forget(unsubscribe);

    Harness {
        session,
        session_manager,
        faux,
        events,
        root: temp,
        _dir: dir,
    }
}
