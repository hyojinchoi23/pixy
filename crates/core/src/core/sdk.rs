use std::{path::PathBuf, sync::Arc};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_agent::{
    Agent, AgentInitialState, AgentOptions,
    types::{AgentMessage, QueueMode, StreamFn, ThinkingLevel},
};
use pixy_ai::types::{
    AnyModel, Model, SimpleStreamOptions, StreamError, StreamHooks, TranscriptContext,
};
use serde_json::Value;
use thiserror::Error;

use crate::utils::paths::PathInputOptions;

use super::{
    agent_session::{AgentSession, AgentSessionConfig},
    auth_guidance::format_no_models_available_message,
    defaults::DEFAULT_THINKING_LEVEL,
    extensions::{
        AfterProviderResponseEvent, BeforeProviderHeadersEvent, BeforeProviderRequestEvent,
        ExtensionRunner, ProviderStreamEvent, SessionStartEvent, ToolDefinition,
    },
    mcp_servers::create_tool_name_matcher,
    model_config::ConfiguredModel,
    model_resolver::{InitialModelOptions, ScopedModel, find_initial_model},
    model_runtime::{
        CreateModelRuntimeOptions, ModelRuntime, ModelsPath, TransformHeaders, VirtualRoute,
        direct_stream_options, failed_stream,
    },
    resource_loader::{
        DefaultResourceLoader, DefaultResourceLoaderOptions, ResourceLoader,
        ResourceLoaderReloadOptions,
    },
    resource_support::resolve_path,
    session_environment::SessionEnvironment,
    session_manager::{NewSessionOptions, SessionSource, SharedSession},
    settings_manager::{
        DEFAULT_TOOL_NAMES, SettingsManager, SettingsManagerCreateOptions, apply_tool_modifiers,
        get_tool_list_error, is_tool_modifier,
    },
    system_prompt::PromptDocsPaths,
    virtual_models::{get_branch_selection, is_virtual_model},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoTools {
    All,
    Builtin,
}

#[derive(Clone, Debug, Default)]
pub struct ToolSelectionOptions {
    pub no_tools: Option<NoTools>,
    pub tools: Option<Vec<String>>,
    pub exclude_tools: Option<Vec<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolSelection {
    pub initial_active_tool_names: Vec<String>,
    pub uses_default_tools: bool,
    pub default_tool_modifiers: Vec<String>,
    pub allowed_tool_names: Option<Vec<String>>,
    pub excluded_tool_names: Option<Vec<String>>,
}

#[derive(Debug, Error, Eq, PartialEq)]
#[error("Invalid tools option: {0}")]
pub struct InvalidToolsOption(pub String);

pub fn resolve_tool_selection(
    settings: &SettingsManager,
    options: &ToolSelectionOptions,
) -> Result<ToolSelection, InvalidToolsOption> {
    if let Some(error) = options.tools.as_deref().and_then(get_tool_list_error) {
        return Err(InvalidToolsOption(error));
    }
    let default_tool_names: Vec<String> = if options.no_tools.is_some() {
        Vec::new()
    } else {
        settings.get_default_tools().unwrap_or_else(|| {
            DEFAULT_TOOL_NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .collect()
        })
    };
    let tool_modifiers = options
        .tools
        .as_ref()
        .filter(|tools| tools.iter().any(|entry| is_tool_modifier(entry)));
    let selected_tool_names = match tool_modifiers {
        Some(modifiers) => Some(apply_tool_modifiers(&default_tool_names, modifiers)),
        None => options.tools.clone(),
    };
    let allowed_tool_names = if tool_modifiers.is_some() {
        if options.no_tools == Some(NoTools::All) {
            selected_tool_names.clone()
        } else {
            None
        }
    } else {
        options
            .tools
            .clone()
            .or_else(|| (options.no_tools == Some(NoTools::All)).then(Vec::new))
    };
    let excluded = options
        .exclude_tools
        .as_deref()
        .map(create_tool_name_matcher);
    let initial_active_tool_names = selected_tool_names
        .unwrap_or(default_tool_names)
        .into_iter()
        .filter(|name| !excluded.as_ref().is_some_and(|matcher| matcher(name)))
        .collect();
    Ok(ToolSelection {
        initial_active_tool_names,
        uses_default_tools: (options.tools.is_none() || tool_modifiers.is_some())
            && options.no_tools.is_none(),
        default_tool_modifiers: tool_modifiers.cloned().unwrap_or_default(),
        allowed_tool_names,
        excluded_tool_names: options.exclude_tools.clone(),
    })
}

#[derive(Default)]
pub struct CreateAgentSessionOptions {
    pub cwd: Option<PathBuf>,
    pub agent_dir: Option<PathBuf>,
    pub model_runtime: Option<ModelRuntime>,
    pub model: Option<Arc<Model>>,
    pub thinking_level: Option<ThinkingLevel>,
    pub scoped_models: Vec<ScopedModel>,
    pub no_tools: Option<NoTools>,
    pub tools: Option<Vec<String>>,
    pub exclude_tools: Option<Vec<String>>,
    pub custom_tools: Vec<ToolDefinition>,
    pub detached_children: Option<Arc<crate::utils::shell::DetachedChildTracker>>,
    pub resource_loader: Option<Box<dyn ResourceLoader + Send>>,
    pub session_manager: Option<SharedSession>,
    pub settings_manager: Option<Arc<Mutex<SettingsManager>>>,
    pub session_start_event: Option<SessionStartEvent>,
    pub stream_fn: Option<StreamFn>,
    pub docs: PromptDocsPaths,
}

pub struct CreateAgentSessionResult {
    pub session: AgentSession,
    pub model_fallback_message: Option<String>,
}

#[derive(Debug, Error)]
pub enum CreateAgentSessionError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    InvalidTools(#[from] InvalidToolsOption),
    #[error("{0}")]
    Session(#[from] super::session_manager::SessionError),
    #[error("{0}")]
    ResourceLoader(#[from] super::resource_loader::ResourceLoaderError),
    #[error("{0}")]
    ModelRuntime(String),
    #[error("{0}")]
    Agent(String),
}

pub type ExtensionRunnerRef = Arc<Mutex<Arc<ExtensionRunner>>>;

struct SessionStreamHooks {
    runner: ExtensionRunnerRef,
}

impl SessionStreamHooks {
    fn runner(&self) -> Arc<ExtensionRunner> {
        self.runner.lock().clone()
    }
}

impl StreamHooks for SessionStreamHooks {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _model: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            let runner = self.runner();
            if runner.has_handlers::<BeforeProviderRequestEvent>() {
                *payload = runner.emit_before_provider_request(payload.clone()).await;
            }
            Ok(())
        })
    }

    fn on_response<'a>(
        &'a self,
        response: &'a pixy_ai::utils::http::HttpResponseInfo,
        _model: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            let runner = self.runner();
            if runner.has_handlers::<AfterProviderResponseEvent>() {
                runner
                    .emit(AfterProviderResponseEvent {
                        status: response.status,
                        headers: response
                            .headers
                            .iter()
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect(),
                    })
                    .await;
            }
            Ok(())
        })
    }

    fn on_provider_stream_event<'a>(
        &'a self,
        event: &'a Value,
        model: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            let runner = self.runner();
            if runner.has_handlers::<ProviderStreamEvent>() {
                runner
                    .emit(ProviderStreamEvent {
                        provider: model.provider.clone(),
                        api: model.api.clone(),
                        model: model.id.clone(),
                        data: event.clone(),
                    })
                    .await;
            }
            Ok(())
        })
    }

    fn on_request_payload<'a>(
        &'a self,
        _payload: &'a mut Value,
        _model: &'a AnyModel,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async { Ok(()) })
    }
}

fn with_configured_prompt_cache(runtime: &ModelRuntime, model: &Arc<Model>) -> Arc<Model> {
    let Some(configured) = runtime
        .get_model(&model.provider, &model.id)
        .and_then(|configured| configured.prompt_cache.clone())
    else {
        return model.clone();
    };
    let mut warmed = (**model).clone();
    let mut cache = warmed.prompt_cache.clone().unwrap_or_default();
    if let Some(short) = configured.get("short").and_then(Value::as_f64) {
        cache.short = Some(short);
    }
    if let Some(long) = configured.get("long").and_then(Value::as_f64) {
        cache.long = Some(long);
    }
    warmed.prompt_cache = Some(cache);
    Arc::new(warmed)
}

pub fn runtime_stream_fn(
    runtime: Arc<Mutex<ModelRuntime>>,
    settings: Arc<Mutex<SettingsManager>>,
    runner: Arc<ExtensionRunner>,
) -> StreamFn {
    runtime_stream_fn_with_ref(runtime, settings, Arc::new(Mutex::new(runner)))
}

pub fn runtime_stream_fn_with_ref(
    runtime: Arc<Mutex<ModelRuntime>>,
    settings: Arc<Mutex<SettingsManager>>,
    runner: ExtensionRunnerRef,
) -> StreamFn {
    stream_fn_with_retry_defaults(runtime, settings, runner, true)
}

fn stream_fn_with_retry_defaults(
    runtime: Arc<Mutex<ModelRuntime>>,
    settings: Arc<Mutex<SettingsManager>>,
    runner: ExtensionRunnerRef,
    retry_defaults: bool,
) -> StreamFn {
    Arc::new(
        move |model: Arc<Model>, context: TranscriptContext, options: SimpleStreamOptions| {
            runtime_stream(
                runtime.clone(),
                settings.clone(),
                runner.clone(),
                retry_defaults,
                model,
                context,
                options,
            )
        },
    )
}

pub fn http_settings(settings: &SettingsManager) -> std::io::Result<(Option<String>, Option<u64>)> {
    let proxy = settings
        .get_global_settings()
        .get("httpProxy")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let idle = settings
        .get_http_idle_timeout_ms()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok((proxy, Some(idle as u64)))
}

pub fn environment_with_http(
    environment: &SessionEnvironment,
    settings: &SettingsManager,
) -> std::io::Result<SessionEnvironment> {
    let (proxy, idle) = http_settings(settings)?;
    Ok(environment.clone().with_http(proxy, idle))
}

pub fn http_settings_source(
    settings: Arc<Mutex<SettingsManager>>,
) -> super::model_runtime::HttpSettingsSource {
    Arc::new(move || http_settings(&settings.lock()).ok())
}

fn runtime_stream(
    runtime: Arc<Mutex<ModelRuntime>>,
    settings: Arc<Mutex<SettingsManager>>,
    runner: ExtensionRunnerRef,
    retry_defaults: bool,
    model: Arc<Model>,
    context: TranscriptContext,
    options: SimpleStreamOptions,
) -> BoxFuture<'static, Result<pixy_ai::types::AssistantMessageEventStream, StreamError>> {
    Box::pin(async move {
        if is_virtual_model(&model.api) {
            let signal = options.stream.signal.clone();
            let pending = runtime
                .lock()
                .begin_direct_route(&model, &context, &options);
            let routed = match pending {
                Ok(pending) => match pending.wait().await {
                    Ok((name, route)) => runtime.lock().finish_route(&name, route),
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };
            return match routed {
                Ok(route) => {
                    let options = direct_stream_options(&model, &route, options);
                    runtime_stream(
                        runtime,
                        settings,
                        runner,
                        retry_defaults,
                        route.model.model.clone(),
                        context,
                        options,
                    )
                    .await
                }
                Err(error) => Ok(failed_stream(
                    &model,
                    StreamError::new(error),
                    signal.as_ref(),
                )),
            };
        }
        let mut options = options;
        let (http_config, http_idle_timeout_ms) = {
            let runtime = runtime.lock();
            options.stream.extra_ca = runtime.session_environment().extra_ca();
            let config = match options.stream.http.clone() {
                Some(config) => Ok(config),
                None => runtime.http_config(),
            };
            (config, runtime.http_idle_timeout_ms())
        };
        {
            let settings = settings.lock();
            let retry = settings.get_provider_retry_settings();
            let idle = http_idle_timeout_ms.unwrap_or(0) as f64;
            let effective = if idle == 0.0 { 2_147_483_647.0 } else { idle };
            options
                .stream
                .timeout_ms
                .get_or_insert(retry.timeout_ms.unwrap_or(effective) as u64);
            if options.stream.websocket_connect_timeout_ms.is_none() {
                options.stream.websocket_connect_timeout_ms =
                    settings.get_websocket_connect_timeout_ms().ok().flatten();
            }
            if retry_defaults && options.stream.max_retries == 0 {
                options.stream.max_retries = retry.max_retries.unwrap_or(0.0) as u32;
            }
            options
                .stream
                .max_retry_delay_ms
                .get_or_insert(retry.max_retry_delay_ms as u64);
        }
        options.stream.hooks.get_or_insert_with(|| {
            Arc::new(SessionStreamHooks {
                runner: runner.clone(),
            })
        });
        let current_runner = runner.lock().clone();
        let signal = options.stream.signal.clone();
        let (configured, access, transport) = {
            let runtime = runtime.lock();
            options.stream.identity = runtime.client_identity();
            let configured = runtime
                .get_model(&model.provider, &model.id)
                .unwrap_or_else(|| {
                    Arc::new(ConfiguredModel {
                        model: model.clone(),
                        input_limits: None,
                        prompt_cache: None,
                        wire_order: None,
                    })
                });
            let access = runtime.one_shot_access(&model.provider);
            let transport = settings.lock().get_transport().to_owned();
            (configured, access, transport)
        };
        let injected = http_config.map(|config| {
            options.stream.http = Some(config);
        });
        let prepared = match injected {
            Ok(()) => {
                access
                    .prepare_request(configured, options, Some(transport))
                    .await
            }
            Err(error) => Err(error),
        };
        let transform = header_transform(current_runner);
        let started = match prepared {
            Ok(mut request) => request
                .transform_headers(Some(&*transform))
                .await
                .and_then(|()| request.start(context)),
            Err(error) => Err(error),
        };
        let stream = started.unwrap_or_else(|error| failed_stream(&model, error, signal.as_ref()));
        Ok(stream)
    })
}

fn header_transform(runner: Arc<ExtensionRunner>) -> Box<TransformHeaders> {
    Box::new(move |headers| {
        let runner = runner.clone();
        Box::pin(async move {
            if runner.has_handlers::<BeforeProviderHeadersEvent>() {
                Ok(runner.emit_before_provider_headers(headers).await)
            } else {
                Ok(headers)
            }
        })
    })
}

pub(crate) fn queue_mode(name: &str) -> QueueMode {
    match name {
        "all" => QueueMode::All,
        _ => QueueMode::OneAtATime,
    }
}

pub async fn create_agent_session(
    environment: &SessionEnvironment,
    options: CreateAgentSessionOptions,
) -> Result<CreateAgentSessionResult, CreateAgentSessionError> {
    let cwd_input = match (&options.cwd, &options.session_manager) {
        (Some(cwd), _) => cwd.clone(),
        (None, Some(manager)) => manager.lock().get_cwd().to_owned(),
        (None, None) => environment.cwd().to_owned(),
    };
    let cwd = resolve_path(
        environment,
        &cwd_input.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let mut env = environment.clone().with_cwd(cwd.clone());
    let agent_dir = match &options.agent_dir {
        Some(dir) => {
            let dir = resolve_path(
                &env,
                &dir.to_string_lossy(),
                None,
                &PathInputOptions::default(),
            );
            env = env.with_agent_dir(dir.clone());
            dir
        }
        None => crate::config::get_agent_dir(&env)?,
    };

    let settings = match options.settings_manager {
        Some(settings) => settings,
        None => Arc::new(Mutex::new(SettingsManager::create(
            &env,
            Some(&agent_dir),
            SettingsManagerCreateOptions::default(),
        )?)),
    };
    let env = environment_with_http(&env, &settings.lock())?;
    let model_runtime = match options.model_runtime {
        Some(runtime) => runtime,
        None => ModelRuntime::create(
            &env,
            CreateModelRuntimeOptions {
                auth_path: options
                    .agent_dir
                    .as_ref()
                    .map(|_| agent_dir.join("auth.json")),
                models_path: if options.agent_dir.is_some() {
                    ModelsPath::File(agent_dir.join("models.json"))
                } else {
                    ModelsPath::Default
                },
                ..Default::default()
            },
        )
        .await
        .map_err(|error| CreateAgentSessionError::ModelRuntime(error.to_string()))?,
    };
    model_runtime.set_http_settings_source(http_settings_source(settings.clone()));
    let model_runtime = Arc::new(Mutex::new(model_runtime));

    let session_manager = match options.session_manager {
        Some(manager) => manager,
        None => Arc::new(Mutex::new(env.session_storage().open_session(
            &env,
            SessionSource::Create {
                directory: None,
                options: NewSessionOptions::default(),
            },
        )?)),
    };
    let resource_loader: Box<dyn ResourceLoader + Send> = match options.resource_loader {
        Some(loader) => loader,
        None => {
            let mut loader = DefaultResourceLoader::new(
                &env,
                &cwd,
                &agent_dir,
                settings.clone(),
                DefaultResourceLoaderOptions::default(),
            );
            loader
                .reload(ResourceLoaderReloadOptions::default())
                .await?;
            Box::new(loader)
        }
    };
    let runner = resource_loader.get_extensions().runner.clone();
    let runner_ref: ExtensionRunnerRef = Arc::new(Mutex::new(runner.clone()));
    for definition in runner.pending_virtual_models() {
        let routing = runner.clone();
        let target = definition.clone();
        let route: VirtualRoute = Arc::new(move |request| {
            let routing = routing.clone();
            let target = target.clone();
            Box::pin(async move { routing.route_pending_virtual_model(&target, request).await })
        });
        let _ = model_runtime
            .lock()
            .register_virtual_model(&definition, route);
    }

    let (existing, has_thinking_entry, session_model) = {
        let manager = session_manager.lock();
        let context = manager.build_session_context();
        let branch = manager.get_branch(None);
        let has_thinking = branch
            .iter()
            .any(|entry| entry["type"] == "thinking_level_change");
        let selection = get_branch_selection(&branch, &|provider, model_id| {
            model_runtime
                .lock()
                .get_model(provider, model_id)
                .map(|configured| configured.model.clone())
        });
        (context, has_thinking, selection)
    };
    let has_existing_session = !existing.messages.is_empty();

    let mut model = options.model;
    let mut model_fallback_message = None;
    if model.is_none()
        && has_existing_session
        && let Some(recorded) = &session_model
    {
        let runtime = model_runtime.lock();
        if let Some(restored) = runtime.get_model(&recorded.0, &recorded.1)
            && runtime.has_configured_auth(&restored.provider)
        {
            model = Some(restored.model.clone());
        }
        if model.is_none() {
            model_fallback_message = Some(format!(
                "Could not restore model {}/{}",
                recorded.0, recorded.1
            ));
        }
    }
    if model.is_none() {
        let initial = {
            let runtime = model_runtime.lock();
            let settings = settings.lock();
            let levels = settings.get_all_model_thinking_levels();
            let level_map: indexmap::IndexMap<String, ThinkingLevel> = levels
                .iter()
                .filter_map(|(key, value)| {
                    let level = value
                        .as_str()
                        .and_then(crate::core::agent_session::parse_thinking_level)?;
                    Some((key.clone(), level))
                })
                .collect();
            find_initial_model(
                &runtime,
                InitialModelOptions {
                    scoped_models: &[],
                    is_continuing: has_existing_session,
                    default_provider: settings.get_default_provider(),
                    default_model_id: settings.get_default_model(),
                    default_thinking_level: settings.get_default_thinking_level(),
                    model_thinking_levels: Some(&level_map),
                },
            )
        };
        match initial {
            Some((found, _)) => {
                model = Some(found.model.clone());
                if let Some(message) = model_fallback_message.as_mut() {
                    message.push_str(&format!(". Using {}/{}", found.provider, found.id));
                }
            }
            None => {
                model_fallback_message = Some(format_no_models_available_message(
                    std::path::Path::new(&options.docs.docs),
                ));
            }
        }
    }

    let mut thinking_level = options.thinking_level;
    if thinking_level.is_none() && has_existing_session {
        thinking_level = if has_thinking_entry {
            crate::core::agent_session::parse_thinking_level(&existing.thinking_level)
        } else {
            Some(
                settings
                    .lock()
                    .get_default_thinking_level()
                    .unwrap_or(DEFAULT_THINKING_LEVEL),
            )
        };
    }
    if thinking_level.is_none()
        && let Some(model) = &model
    {
        thinking_level = settings
            .lock()
            .get_model_thinking_level(&model.provider, &model.id);
    }
    let thinking_level = thinking_level.unwrap_or_else(|| {
        settings
            .lock()
            .get_default_thinking_level()
            .unwrap_or(DEFAULT_THINKING_LEVEL)
    });
    let thinking_level = match &model {
        Some(model) => pixy_ai::models::clamp_thinking_level(model, thinking_level),
        None => ThinkingLevel::Off,
    };

    let selection = resolve_tool_selection(
        &settings.lock(),
        &ToolSelectionOptions {
            no_tools: options.no_tools,
            tools: options.tools.clone(),
            exclude_tools: options.exclude_tools.clone(),
        },
    )?;

    let custom_stream = options.stream_fn.is_some();
    let stream_fn = match options.stream_fn {
        Some(stream_fn) => stream_fn,
        None => {
            runtime_stream_fn_with_ref(model_runtime.clone(), settings.clone(), runner_ref.clone())
        }
    };
    let agent_cell: Arc<Mutex<Option<pixy_agent::WeakAgent>>> = Arc::default();
    let cache_warmer = (!custom_stream).then(|| {
        let mode_settings = settings.clone();
        let decision_runner = runner_ref.clone();
        crate::core::cache_warmer::CacheWarmer::new(
            stream_fn_with_retry_defaults(
                model_runtime.clone(),
                settings.clone(),
                runner_ref.clone(),
                false,
            ),
            session_manager.clone(),
            Arc::new(move || mode_settings.lock().get_cache_warming_mode().to_owned()),
            Some(Arc::new(move |event| {
                let runner = decision_runner.lock().clone();
                Box::pin(async move {
                    match runner.emit_cache_warming_decision(event).await {
                        crate::core::extensions::CacheWarmingAction::Warm => {
                            pixy_ai::cache_warming::CacheWarmingAction::Warm
                        }
                        crate::core::extensions::CacheWarmingAction::Stop => {
                            pixy_ai::cache_warming::CacheWarmingAction::Stop
                        }
                    }
                })
            })),
            None,
        )
    });
    let stream_fn: StreamFn = match &cache_warmer {
        None => stream_fn,
        Some(warmer) => {
            let warmer = warmer.clone();
            let inner = stream_fn;
            let session_id = session_manager.lock().get_session_id().to_owned();
            let cell = agent_cell.clone();
            let warm_runtime = model_runtime.clone();
            Arc::new(
                move |model: Arc<Model>,
                      context: TranscriptContext,
                      options: SimpleStreamOptions| {
                    if options.stream.session_id.as_deref() == Some(session_id.as_str()) {
                        let captured = cell
                            .lock()
                            .as_ref()
                            .and_then(pixy_agent::WeakAgent::upgrade)
                            .map(|agent| agent.state().messages)
                            .unwrap_or_default();
                        let cell = cell.clone();
                        let requested = model.clone();
                        let mut warm_options = options.clone();
                        let warm_model = {
                            let runtime = warm_runtime.lock();
                            runtime.apply_cache_retention_default(&mut warm_options.stream);
                            with_configured_prompt_cache(&runtime, &model)
                        };
                        let ttl_ms = pixy_ai::cache_warming::get_prompt_cache_ttl_ms(
                            &warm_model,
                            Some(&warm_options),
                        );
                        warmer.start_with_ttl(
                            crate::core::cache_warmer::CacheWarmRequest {
                                model: warm_model,
                                context: context.clone(),
                                options: options.clone(),
                            },
                            Arc::new(move || {
                                let Some(agent) = cell
                                    .lock()
                                    .as_ref()
                                    .and_then(pixy_agent::WeakAgent::upgrade)
                                else {
                                    return false;
                                };
                                let state = agent.state();
                                state.model.provider == requested.provider
                                    && state.model.id == requested.id
                                    && captured.len() <= state.messages.len()
                                    && captured
                                        .iter()
                                        .zip(state.messages.iter())
                                        .all(|(left, right)| left.is_same_message(right))
                            }),
                            ttl_ms,
                        );
                    }
                    inner(model, context, options)
                },
            )
        }
    };
    let (steering, follow_up) = {
        let settings = settings.lock();
        (
            queue_mode(settings.get_steering_mode()),
            queue_mode(settings.get_follow_up_mode()),
        )
    };
    let existing_messages: Vec<AgentMessage> = existing
        .messages
        .iter()
        .filter_map(|message| serde_json::from_value((**message).clone()).ok())
        .collect();
    let mut stream_options = SimpleStreamOptions::default();
    stream_options.stream.session_id = Some(session_manager.lock().get_session_id().to_owned());
    stream_options.stream.transport = Some(settings.lock().get_transport().to_owned());
    let agent = Agent::new(AgentOptions {
        initial_state: Some(Arc::new(AgentInitialState {
            system_prompt: None,
            model: model.clone(),
            thinking_level: Some(thinking_level),
            tools: Vec::new(),
            messages: existing_messages,
        })),
        stream_fn: Some(stream_fn),
        stream_options,
        steering_mode: steering,
        follow_up_mode: follow_up,
        ..AgentOptions::default()
    })
    .map_err(|error| CreateAgentSessionError::Agent(error.message))?;
    *agent_cell.lock() = Some(agent.downgrade());

    {
        let mut manager = session_manager.lock();
        if has_existing_session {
            if !has_thinking_entry {
                let _ = manager.append_thinking_level_change(
                    crate::core::agent_session::thinking_level_name(thinking_level),
                );
            }
        } else {
            if let Some(model) = &model {
                let _ = manager.append_model_change(&model.provider, &model.id);
            }
            let _ = manager.append_thinking_level_change(
                crate::core::agent_session::thinking_level_name(thinking_level),
            );
        }
    }

    let mut config = AgentSessionConfig::new(
        agent,
        session_manager,
        settings,
        env,
        model_runtime,
        resource_loader,
    );
    config.cwd = cwd;
    config.custom_stream = custom_stream;
    config.cache_warmer = cache_warmer;
    config.scoped_models = options.scoped_models;
    config.custom_tools = options.custom_tools;
    config.detached_children = options.detached_children;
    config.initial_active_tool_names = Some(selection.initial_active_tool_names);
    config.uses_default_tools = selection.uses_default_tools;
    config.default_tool_modifiers = selection.default_tool_modifiers;
    config.allowed_tool_names = selection.allowed_tool_names;
    config.excluded_tool_names = selection.excluded_tool_names;
    config.docs = options.docs;
    config.session_start_event = options.session_start_event;
    config.runner_ref = Some(runner_ref);
    let session = AgentSession::new(config).await;
    Ok(CreateAgentSessionResult {
        session,
        model_fallback_message,
    })
}
