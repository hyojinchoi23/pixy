use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_ai::{auth::types::AuthOperationOptions, types::ImageContent};
use pixy_identity::{ENV_OFFLINE, ENV_SKIP_VERSION_CHECK, ENV_STARTUP_BENCHMARK};
use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;

use crate::{
    cli::{
        agent_dir_arg::apply_agent_dir_arg,
        args::{
            Args, DiagnosticKind, ExtensionFlag, normalize_session_name, parse_args, print_help,
        },
        file_processor::process_file_arguments,
        initial_message::{InitialMessageInput, build_initial_message},
    },
    config::{ENV_SESSION_DIR, PackageAssets, PackageLayout, expand_tilde_path},
    core::timings::{TimingLabel, Timings},
    core::{
        agent_session_runtime::{
            AgentSessionRuntime, AgentSessionRuntimeServices, CreateAgentSessionRuntimeFactory,
            CreateAgentSessionRuntimeOptions, CreateAgentSessionRuntimeResult, RuntimeFactoryError,
            create_agent_session_runtime,
        },
        agent_session_services::{
            AgentSessionRuntimeDiagnostic, AgentSessionServices, CreateAgentSessionServicesOptions,
            RuntimeDiagnosticKind, create_agent_session_services,
        },
        auth_guidance::format_no_api_key_found_message,
        extensions::{ExtensionMode, ExtensionRunner, ProjectTrustContext},
        model_resolver::{
            ResolveCliModelOptions, ScopedModel, resolve_cli_model,
            resolve_model_scope_with_diagnostics,
        },
        model_runtime::{CatalogRefreshOptions, refresh_shared_catalogs},
        output_guard::OutputGuard,
        project_trust::{
            DefaultProjectTrust, ResolveProjectTrustedOptions, resolve_project_trusted,
        },
        resource_loader::{
            DefaultResourceLoaderOptions, InlineExtension, LoadExtensionsResult,
            ProjectTrustResolver, ResourceLoader, ResourceLoaderReloadOptions,
        },
        sdk::{CreateAgentSessionOptions, NoTools, create_agent_session},
        session_cwd::{MissingSessionCwdError, SessionCwdIssue, get_missing_session_cwd_issue},
        session_environment::SessionEnvironment,
        session_manager::{SessionStorage, SharedSession, assert_valid_session_id},
        settings_diagnostics::{collect_settings_diagnostics, deduplicate_diagnostics},
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
        system_prompt::PromptDocsPaths,
        trust_manager::{ProjectTrustStore, has_trust_requiring_project_resources},
    },
    extensions::{
        built_in_extensions_with_http,
        codemode::execute::CodemodeWorkerLimiter,
        mcp::cli::{McpCommandOptions, run_mcp_command},
    },
    main::{
        AppMode, commands,
        console::{Console, Style},
        is_plain_runtime_metadata_command, resolve_app_mode,
        session_select::{LineReader, SessionRequest, create_session_manager},
        to_print_output_mode,
    },
    modes::{
        diagnostics_stderr::write_diagnostics_to_stderr,
        print_mode::{PrintModeIo, PrintModeOptions, PrintModeProcess, run_print_mode},
        rpc::rpc_mode::{RpcModeIo, run_rpc_mode},
    },
    utils::{
        paths::{is_local_path, resolve_path},
        shell::DetachedChildTracker,
        text::trim_js,
    },
};

pub type StdinReader = Box<dyn FnOnce() -> BoxFuture<'static, Option<String>> + Send>;

/// Opens the process input that RPC mode reads its JSON lines from. Print and JSON mode never
/// call it.
pub type RpcInputOpener = Box<dyn FnOnce() -> Box<dyn AsyncRead + Send + Unpin> + Send>;

pub struct EntryIo {
    pub output: OutputGuard,
    pub process: Arc<dyn PrintModeProcess>,
    pub detached_children: Arc<DetachedChildTracker>,
    pub stdin: StdinReader,
    pub read_line: LineReader,
    pub rpc_input: RpcInputOpener,
}

pub struct EntryRequest {
    pub argv: Vec<String>,
    pub environment: SessionEnvironment,
    pub package_dir: PathBuf,
}

#[derive(Debug, Eq, PartialEq)]
pub enum EntryOutcome {
    Exit(i32),
    Original,
}

const EXTENSION_LOAD_FAILURE_FRAGMENT: &str = "Failed to load extension";

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

fn resolve_session_dir(
    argument: Option<&str>,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Option<Option<PathBuf>> {
    Some(match non_empty(argument) {
        Some(dir) => Some(expand_tilde_path(Path::new(dir), environment).ok()?),
        None => match environment
            .env(ENV_SESSION_DIR)
            .filter(|dir| !dir.is_empty())
        {
            Some(dir) => Some(expand_tilde_path(Path::new(&dir), environment).ok()?),
            None => {
                let settings = SettingsManager::create(
                    environment,
                    Some(agent_dir),
                    SettingsManagerCreateOptions::default(),
                )
                .ok()?;
                settings.get_session_dir().ok()?
            }
        },
    })
}

/// The session directory a `pixy serve` session stores into when no `--session-dir` is given:
/// `PIXY_CODING_AGENT_SESSION_DIR`, else the `sessionDir` setting, else `None` for the default.
pub fn serve_session_dir(environment: &SessionEnvironment) -> Result<Option<PathBuf>, String> {
    let agent_dir = crate::config::get_agent_dir(environment).map_err(|e| e.to_string())?;
    resolve_session_dir(None, environment, &agent_dir)
        .ok_or_else(|| "The session directory could not be resolved".to_owned())
}

fn extension_mode(mode: AppMode) -> ExtensionMode {
    match mode {
        AppMode::Rpc => ExtensionMode::Rpc,
        AppMode::Json => ExtensionMode::Json,
        _ => ExtensionMode::Print,
    }
}

fn diagnostic(kind: RuntimeDiagnosticKind, message: String) -> AgentSessionRuntimeDiagnostic {
    AgentSessionRuntimeDiagnostic { kind, message }
}

fn warning(message: String) -> AgentSessionRuntimeDiagnostic {
    diagnostic(RuntimeDiagnosticKind::Warning, message)
}

fn error(message: String) -> AgentSessionRuntimeDiagnostic {
    diagnostic(RuntimeDiagnosticKind::Error, message)
}

fn resolve_cli_paths(paths: &Option<Vec<String>>, environment: &SessionEnvironment) -> Vec<String> {
    paths
        .iter()
        .flatten()
        .map(|value| {
            if is_local_path(value) {
                resolve_path(Path::new(value), environment).map_or_else(
                    |_| value.clone(),
                    |path| path.to_string_lossy().into_owned(),
                )
            } else {
                value.clone()
            }
        })
        .collect()
}

#[derive(Clone)]
struct FactoryContext {
    parsed: Arc<Args>,
    docs: PromptDocsPaths,
    limiter: Arc<CodemodeWorkerLimiter>,
    default_project_trust: DefaultProjectTrust,
    mode: ExtensionMode,
    startup_environment: SessionEnvironment,
    trust_by_cwd: Arc<Mutex<HashMap<PathBuf, bool>>>,
}

fn trust_resolver(
    resolve: impl for<'a> FnOnce(&'a LoadExtensionsResult) -> BoxFuture<'a, bool> + Send + 'static,
) -> ProjectTrustResolver {
    Box::new(resolve)
}

struct LoadedServices {
    services: AgentSessionServices,
    diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
}

async fn load_services(
    environment: &SessionEnvironment,
    agent_dir: &Path,
    cwd: &Path,
    context: &FactoryContext,
    trust_context: Option<ProjectTrustContext>,
) -> Result<LoadedServices, RuntimeFactoryError> {
    let parsed = &context.parsed;
    let trust_store = ProjectTrustStore::new(environment, agent_dir);
    let cached = context.trust_by_cwd.lock().get(cwd).copied();
    let has_resources = has_trust_requiring_project_resources(environment, cwd);
    let should_resolve =
        parsed.project_trust_override.is_none() && cached.is_none() && has_resources;
    let project_trusted = if should_resolve {
        false
    } else {
        let stored = trust_store
            .get(cwd)
            .map_err(|failure| RuntimeFactoryError::from(failure.to_string()))?;
        cached
            .or(parsed.project_trust_override)
            .or(stored)
            .unwrap_or(!has_resources)
    };
    let trust_diagnostics = Arc::new(Mutex::new(Vec::<AgentSessionRuntimeDiagnostic>::new()));
    let resolve_project_trust = should_resolve.then(|| {
        let environment = environment.clone();
        let agent_dir = agent_dir.to_owned();
        let cwd = cwd.to_owned();
        let default_trust = context.default_project_trust;
        let trust_override = parsed.project_trust_override;
        let cache = context.trust_by_cwd.clone();
        let sink = trust_diagnostics.clone();
        let project_trust_context = trust_context.unwrap_or_else(|| {
            crate::cli::project_trust::create_project_trust_context(cwd.clone(), context.mode)
        });
        trust_resolver(move |extensions: &LoadExtensionsResult| {
            let runner: Arc<ExtensionRunner> = extensions.runner.clone();
            Box::pin(async move {
                let store = ProjectTrustStore::new(&environment, &agent_dir);
                let report = move |message: String| sink.lock().push(warning(message));
                let trusted = resolve_project_trusted(ResolveProjectTrustedOptions {
                    environment: &environment,
                    cwd: cwd.clone(),
                    trust_store: &store,
                    trust_override,
                    default_project_trust: Some(default_trust),
                    runner: Some(&runner),
                    project_trust_context,
                    on_extension_error: Some(&report),
                })
                .await
                .unwrap_or(false);
                cache.lock().insert(cwd, trusted);
                trusted
            })
        })
    });
    let settings_manager = Arc::new(Mutex::new(SettingsManager::create(
        environment,
        Some(agent_dir),
        SettingsManagerCreateOptions { project_trusted },
    )?));
    let environment =
        &crate::core::sdk::environment_with_http(environment, &settings_manager.lock())?;
    let extension_factories = built_in_extensions_with_http(
        context.limiter.clone(),
        Some(
            Path::new(&context.docs.docs)
                .join("codemode.md")
                .to_string_lossy()
                .into_owned(),
        ),
        environment.http_config(),
    )
    .into_iter()
    .map(|extension| InlineExtension {
        name: Some(extension.name.to_owned()),
        factory: extension.factory,
        builtin: true,
        hidden: true,
        replaceable: extension.replaceable,
    })
    .collect();
    let startup = &context.startup_environment;
    let services = create_agent_session_services(
        environment,
        CreateAgentSessionServicesOptions {
            cwd: cwd.to_owned(),
            agent_dir: Some(agent_dir.to_owned()),
            settings_manager: Some(settings_manager),
            extension_flag_values: parsed
                .unknown_flags
                .iter()
                .map(|(name, value)| {
                    (
                        name.clone(),
                        match value {
                            crate::cli::args::FlagValue::Boolean(flag) => {
                                crate::core::extensions::FlagValue::Boolean(*flag)
                            }
                            crate::cli::args::FlagValue::String(text) => {
                                crate::core::extensions::FlagValue::String(text.clone())
                            }
                        },
                    )
                })
                .collect(),
            resource_loader_reload_options: ResourceLoaderReloadOptions {
                resolve_project_trust,
            },
            resource_loader_options: DefaultResourceLoaderOptions {
                additional_extension_paths: resolve_cli_paths(&parsed.extensions, startup),
                additional_skill_paths: resolve_cli_paths(&parsed.skills, startup),
                additional_prompt_template_paths: resolve_cli_paths(
                    &parsed.prompt_templates,
                    startup,
                ),
                additional_theme_paths: resolve_cli_paths(&parsed.themes, startup),
                no_extensions: parsed.no_extensions,
                disabled_builtin_extensions: if parsed.no_mcp {
                    vec!["mcp".to_owned()]
                } else {
                    Vec::new()
                },
                no_skills: parsed.no_skills,
                no_prompt_templates: parsed.no_prompt_templates,
                no_themes: parsed.no_themes,
                theme_json_validator: Some(crate::modes::interactive::theme::validate_theme_json),
                no_context_files: parsed.no_context_files,
                system_prompt: parsed.system_prompt.clone(),
                append_system_prompt: parsed.append_system_prompt.clone(),
                extension_factories,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await?;
    let mut diagnostics = std::mem::take(&mut *trust_diagnostics.lock());
    diagnostics.extend(services.diagnostics.iter().cloned());
    diagnostics.extend(collect_settings_diagnostics(&services.settings_manager));
    let loaded = services.resource_loader.get_extensions();
    diagnostics.extend(loaded.errors.iter().map(|load_error| {
        error(format!(
            "{EXTENSION_LOAD_FAILURE_FRAGMENT} \"{}\": {}",
            load_error.path.display(),
            load_error.error
        ))
    }));
    diagnostics.extend(loaded.warnings.iter().map(|extension_warning| {
        warning(format!(
            "Extension package \"{}\": {}",
            extension_warning.path.display(),
            extension_warning.warning
        ))
    }));
    Ok(LoadedServices {
        services,
        diagnostics,
    })
}

struct SessionOptions {
    model: Option<Arc<pixy_ai::types::Model>>,
    thinking_level: Option<pixy_ai::types::ThinkingLevel>,
    cli_thinking_from_model: bool,
    scoped_models: Vec<ScopedModel>,
    no_tools: Option<NoTools>,
    diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
}

fn build_session_options(
    parsed: &Args,
    scoped_models: Vec<ScopedModel>,
    has_existing_session: bool,
    services: &AgentSessionServices,
) -> SessionOptions {
    let mut options = SessionOptions {
        model: None,
        thinking_level: None,
        cli_thinking_from_model: false,
        scoped_models,
        no_tools: None,
        diagnostics: Vec::new(),
    };
    if let Some(provider) = &parsed.provider
        && parsed.model.is_none()
    {
        options.diagnostics.push(error(format!(
            "--provider requires --model (for example: --provider {provider} --model <pattern>)"
        )));
    }
    if parsed.model.is_some() {
        match resolve_cli_model(
            &services.model_runtime,
            ResolveCliModelOptions {
                cli_provider: parsed.provider.as_deref(),
                cli_model: parsed.model.as_deref(),
                cli_thinking: parsed.thinking,
                inline_api_key: parsed.api_key.is_some(),
            },
        ) {
            Ok(Some(resolved)) => {
                if let Some(message) = resolved.warning {
                    options.diagnostics.push(warning(message));
                }
                options.model = Some(resolved.model.model.clone());
                if parsed.thinking.is_none() && resolved.thinking_level.is_some() {
                    options.thinking_level = resolved.thinking_level;
                    options.cli_thinking_from_model = true;
                }
            }
            Ok(None) => {}
            Err(failure) => options.diagnostics.push(error(failure.to_string())),
        }
    }
    if options.model.is_none() && !options.scoped_models.is_empty() && !has_existing_session {
        let settings = services.settings_manager.lock();
        let saved = settings
            .get_default_provider()
            .zip(settings.get_default_model())
            .and_then(|(provider, id)| services.model_runtime.get_model(provider, id));
        let saved_in_scope = saved.and_then(|saved| {
            options.scoped_models.iter().find(|scoped| {
                scoped.model.provider == saved.provider && scoped.model.id == saved.id
            })
        });
        let chosen = saved_in_scope.unwrap_or(&options.scoped_models[0]);
        options.model = Some(chosen.model.model.clone());
        if parsed.thinking.is_none() && chosen.thinking_level.is_some() {
            options.thinking_level = chosen.thinking_level;
        }
    }
    if parsed.thinking.is_some() {
        options.thinking_level = parsed.thinking;
    }
    options.no_tools = if parsed.no_tools {
        Some(NoTools::All)
    } else if parsed.no_builtin_tools {
        Some(NoTools::Builtin)
    } else {
        None
    };
    options
}

fn runtime_factory(
    environment: SessionEnvironment,
    context: FactoryContext,
    detached_children: Arc<DetachedChildTracker>,
) -> CreateAgentSessionRuntimeFactory {
    Arc::new(move |options: CreateAgentSessionRuntimeOptions| {
        let environment = environment.clone().with_cwd(&options.cwd);
        let context = context.clone();
        let parsed = context.parsed.clone();
        let docs = context.docs.clone();
        let detached_children = detached_children.clone();
        Box::pin(async move {
            let LoadedServices {
                mut services,
                mut diagnostics,
            } = load_services(
                &environment,
                &options.agent_dir,
                &options.cwd,
                &context,
                options.project_trust_context.clone(),
            )
            .await?;
            let runtime_services = AgentSessionRuntimeServices::from(&services);
            let patterns = parsed
                .models
                .clone()
                .or_else(|| services.settings_manager.lock().get_enabled_models())
                .unwrap_or_default();
            let mut scoped_models = Vec::new();
            if !patterns.is_empty() {
                let resolved = resolve_model_scope_with_diagnostics(
                    &patterns,
                    &mut services.model_runtime,
                    AuthOperationOptions::default(),
                )
                .await
                .map_err(|failure| RuntimeFactoryError::from(failure.to_string()))?;
                diagnostics.extend(
                    resolved
                        .diagnostics
                        .into_iter()
                        .map(|diagnostic| warning(diagnostic.message)),
                );
                scoped_models = resolved.scoped_models;
            }
            let has_existing_session = !options
                .session_manager
                .lock()
                .build_session_context()
                .messages
                .is_empty();
            let session_options =
                build_session_options(&parsed, scoped_models, has_existing_session, &services);
            diagnostics.extend(session_options.diagnostics);
            if let Some(api_key) = &parsed.api_key {
                match &session_options.model {
                    Some(model) => services
                        .model_runtime
                        .set_runtime_api_key(&model.provider, api_key.clone()),
                    None => diagnostics.push(error(
                        "--api-key requires a model to be specified via --model, --provider/--model, or --models"
                            .to_owned(),
                    )),
                }
            }
            let created = create_agent_session(
                &environment,
                CreateAgentSessionOptions {
                    cwd: Some(services.cwd),
                    agent_dir: Some(services.agent_dir),
                    model_runtime: Some(services.model_runtime),
                    model: session_options.model,
                    thinking_level: session_options.thinking_level,
                    scoped_models: session_options.scoped_models,
                    no_tools: session_options.no_tools,
                    tools: parsed.tools.clone(),
                    exclude_tools: parsed.exclude_tools.clone(),
                    detached_children: Some(detached_children),
                    resource_loader: Some(Box::new(services.resource_loader)),
                    session_manager: Some(options.session_manager),
                    settings_manager: Some(services.settings_manager),
                    session_start_event: options.session_start_event,
                    docs,
                    ..Default::default()
                },
            )
            .await?;
            if created.session.model().is_some()
                && (parsed.thinking.is_some() || session_options.cli_thinking_from_model)
            {
                created
                    .session
                    .set_thinking_level(created.session.thinking_level());
            }
            if let Some(message) = &created.model_fallback_message
                && created.session.model().is_some()
            {
                diagnostics.push(warning(message.clone()));
            }
            Ok(CreateAgentSessionRuntimeResult {
                session: created.session,
                model_fallback_message: created.model_fallback_message,
                services: runtime_services,
                diagnostics,
            })
        })
    })
}

async fn restore_blocking(snapshot: SessionFileSnapshot, manager: SharedSession) {
    let _ = tokio::task::spawn_blocking(move || snapshot.restore(&**manager.lock())).await;
}

struct SessionFileSnapshot {
    path: Option<PathBuf>,
    bytes: Option<Vec<u8>>,
}

impl SessionFileSnapshot {
    fn take(manager: &dyn SessionStorage) -> Self {
        let path = manager.get_session_file().map(Path::to_owned);
        let bytes = path.as_deref().and_then(|path| std::fs::read(path).ok());
        let unreadable = bytes.is_none() && path.as_deref().is_some_and(Path::exists);
        Self {
            path: path.filter(|_| !unreadable),
            bytes,
        }
    }

    fn restore(&self, manager: &dyn SessionStorage) {
        let Some(path) = &self.path else { return };
        let own_ids: std::collections::HashSet<String> = manager
            .get_entries()
            .iter()
            .chain(manager.get_header())
            .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
            .collect();
        restore_session_file(path, self.bytes.as_deref(), &own_ids);
    }
}

/// Undoes this process's appends to a session file: cuts the file back to `snapshot` only when
/// everything after it carries an id in `own_ids`, and leaves it alone when another process wrote.
#[doc(hidden)]
pub fn restore_session_file(
    path: &Path,
    snapshot: Option<&[u8]>,
    own_ids: &std::collections::HashSet<String>,
) {
    let Ok(current) = std::fs::read(path) else {
        return;
    };
    let only_own = |tail: &[u8]| {
        String::from_utf8_lossy(tail)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .all(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .and_then(|entry| entry["id"].as_str().map(|id| own_ids.contains(id)))
                    .unwrap_or(false)
            })
    };
    match snapshot {
        Some(bytes) => {
            if current.len() > bytes.len()
                && current.starts_with(bytes)
                && only_own(&current[bytes.len()..])
                && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path)
            {
                let _ = file.set_len(bytes.len() as u64);
            }
        }
        None => {
            if only_own(&current) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

fn exit(code: i32) -> EntryOutcome {
    EntryOutcome::Exit(code)
}

fn fail(console: &Console, message: &str) -> EntryOutcome {
    console.error_line(Style::Red, message);
    exit(1)
}

fn session_flag_conflicts(parsed: &Args, with_no_session: bool, flags: &mut Vec<&'static str>) {
    if parsed
        .session
        .as_ref()
        .is_some_and(|session| !session.is_empty())
    {
        flags.push("--session");
    }
    if parsed.continue_session {
        flags.push("--continue");
    }
    if parsed.resume {
        flags.push("--resume");
    }
    if with_no_session && parsed.no_session {
        flags.push("--no-session");
    }
}

fn validate_session_flags(parsed: &Args, console: &Console) -> Option<EntryOutcome> {
    if parsed.fork.as_ref().is_some_and(|fork| !fork.is_empty()) {
        let mut flags = Vec::new();
        session_flag_conflicts(parsed, true, &mut flags);
        if !flags.is_empty() {
            return Some(fail(
                console,
                &format!("Error: --fork cannot be combined with {}", flags.join(", ")),
            ));
        }
    }
    if let Some(id) = &parsed.session_id {
        let mut flags = Vec::new();
        session_flag_conflicts(parsed, false, &mut flags);
        if !flags.is_empty() {
            return Some(fail(
                console,
                &format!(
                    "Error: --session-id cannot be combined with {}",
                    flags.join(", ")
                ),
            ));
        }
        if let Err(failure) = assert_valid_session_id(id) {
            return Some(fail(console, &format!("Error: {failure}")));
        }
    }
    None
}

fn missing_cwd_error(issue: SessionCwdIssue) -> String {
    MissingSessionCwdError { issue }.to_string()
}

fn extension_flags_of(runner: &ExtensionRunner) -> Vec<(String, bool, Option<String>, String)> {
    runner
        .get_flags()
        .into_values()
        .map(|flag| {
            (
                flag.name,
                matches!(flag.kind, crate::core::extensions::FlagType::String),
                flag.description,
                flag.extension_path.display().to_string(),
            )
        })
        .collect()
}

async fn run_help_or_list_models(
    parsed: &Args,
    console: &Console,
    io: &EntryIo,
    environment: &SessionEnvironment,
    agent_dir: &Path,
    context: &FactoryContext,
    mut startup_diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
) -> EntryOutcome {
    let loaded = match load_services(environment, agent_dir, environment.cwd(), context, None).await
    {
        Ok(loaded) => loaded,
        Err(failure) => return fail(console, &format!("Error: {failure}")),
    };
    startup_diagnostics.extend(loaded.diagnostics);
    let startup_diagnostics = deduplicate_diagnostics(startup_diagnostics);
    let _ = write_diagnostics_to_stderr(&io.output, &startup_diagnostics);
    let mut services = loaded.services;
    if parsed.help {
        let flags = extension_flags_of(&services.resource_loader.get_extensions().runner);
        let flags: Vec<ExtensionFlag<'_>> = flags
            .iter()
            .map(|(name, takes_value, description, path)| ExtensionFlag {
                name,
                takes_value: *takes_value,
                description: description.as_deref(),
                extension_path: path,
            })
            .collect();
        let mut text = Vec::new();
        if print_help(&mut text, environment.app_config(), &flags).is_err() {
            return exit(1);
        }
        let _ = io.output.write_stdout(&String::from_utf8_lossy(&text));
        return exit(0);
    }
    let search = match &parsed.list_models {
        Some(crate::cli::args::ListModels::Search(text)) => Some(text.as_str()),
        _ => None,
    };
    let docs_path = Path::new(&context.docs.docs);
    match crate::cli::list_models::list_models(
        console,
        &mut services.model_runtime,
        search,
        docs_path,
    )
    .await
    {
        Ok(()) => exit(0),
        Err(message) => fail(console, &format!("Error: {message}")),
    }
}

fn normalize_environment(
    offline_arg: bool,
    environment: SessionEnvironment,
) -> Result<(SessionEnvironment, PathBuf), ()> {
    let mut environment = environment;
    if offline_arg || environment.product_env().offline().is_enabled() {
        environment =
            environment.with_env_overrides(&[(ENV_OFFLINE, "1"), (ENV_SKIP_VERSION_CHECK, "1")]);
    }
    environment = environment.with_env_removed(&["OSC7577_TOKEN"]);
    let agent_dir = crate::config::get_agent_dir(&environment)
        .and_then(|dir| resolve_path(&dir, &environment))
        .map_err(|_| ())?;
    Ok((environment.with_agent_dir(&agent_dir), agent_dir))
}

fn with_session_http(
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Result<SessionEnvironment, String> {
    if environment.http_proxy_setting().is_some() || environment.http_idle_timeout_ms().is_some() {
        return Ok(environment.clone());
    }
    let Ok(settings) = SettingsManager::create(
        environment,
        Some(agent_dir),
        SettingsManagerCreateOptions {
            project_trusted: false,
        },
    ) else {
        return Ok(environment.clone());
    };
    crate::core::sdk::environment_with_http(environment, &settings)
        .map_err(|error| error.to_string())
}

fn start_catalog_refresh(runtime: &AgentSessionRuntime, environment: &SessionEnvironment) {
    if environment.product_env().offline().is_enabled() {
        return;
    }
    let model_runtime = runtime.session().model_runtime().clone();
    let signal = CancellationToken::new();
    let timeout = signal.clone();
    tokio::spawn(async move {
        let timer = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            timeout.cancel();
        });
        let _ = refresh_shared_catalogs(
            &model_runtime,
            CatalogRefreshOptions {
                signal,
                ..Default::default()
            },
        )
        .await;
        timer.abort();
    });
}

pub fn extra_ca_warning(environment: &SessionEnvironment) -> Option<String> {
    let _ = environment.http_config();
    environment.extra_ca().warning()
}

/// Runs the command line the way the original `main()` does for print, JSON and RPC mode, plus
/// the management commands, help, version, export and model listing. It answers
/// `EntryOutcome::Original` only for the cases still owned by other units (user TS extensions,
/// proxy settings are applied).
pub async fn run_entry(request: EntryRequest, io: EntryIo) -> EntryOutcome {
    let output = io.output.clone();
    let outcome = run_entry_inner(request, io).await;
    let _ = output.flush_raw_stdout().await;
    outcome
}

async fn run_entry_inner(request: EntryRequest, io: EntryIo) -> EntryOutcome {
    let EntryRequest {
        argv,
        environment,
        package_dir,
    } = request;
    let mut environment = crate::cli::setup::setup_cli(environment);
    let console = Console::new(io.output.clone(), &environment);
    let timings = Timings::from_environment(&environment);
    timings.reset(TimingLabel::Main);
    let print_timings = || {
        if let Some(report) = timings.render() {
            for line in report.strip_suffix('\n').unwrap_or(&report).split('\n') {
                console.error(line);
            }
        }
    };
    let agent_dir_arg = match apply_agent_dir_arg(&argv, &mut environment) {
        Ok(arg) => arg,
        Err(failure) => return fail(&console, &format!("Error: {failure}")),
    };
    let args = agent_dir_arg.args;
    let offline_arg = args.iter().any(|arg| arg == "--offline");
    let Ok((normalized, agent_dir)) = normalize_environment(offline_arg, environment) else {
        return fail(&console, "Error: Cannot resolve the agent directory");
    };
    environment = match with_session_http(&normalized, &agent_dir) {
        Ok(environment) => environment,
        Err(message) => return fail(&console, &format!("Error: {message}")),
    };
    if let Some(code) =
        commands::auth::handle_auth_command(&args, &console, &environment, &agent_dir).await
    {
        return exit(code);
    }
    if !environment.cwd().exists() {
        return fail(&console, &format!("Error: {}", super::DELETED_CWD_MESSAGE));
    }
    if let Some(code) = crate::package_manager_cli::handle_package_command(
        &args,
        crate::package_manager_cli::PackageCommandContext {
            console: &console,
            environment: &environment,
            agent_dir: &agent_dir,
        },
    )
    .await
    {
        return exit(code);
    }
    if let Some(code) = crate::package_manager_cli::config::handle_config_command(
        &args,
        &console,
        &environment,
        &agent_dir,
    )
    .await
    {
        return exit(code);
    }
    if args.first().is_some_and(|arg| arg == "mcp") {
        let mut options = McpCommandOptions::new(
            environment.clone(),
            environment.cwd().to_owned(),
            agent_dir.clone(),
        );
        let log = console.clone();
        options.log = Some(Arc::new(move |line| log.log(line)));
        let err = console.clone();
        options.error = Some(Arc::new(move |line| err.error(line)));
        return exit(run_mcp_command(args[1..].to_vec(), options).await);
    }

    let parsed = parse_args(&args);
    for diagnostic in &parsed.diagnostics {
        let (style, label) = match diagnostic.kind {
            DiagnosticKind::Error => (Style::Red, "Error"),
            DiagnosticKind::Warning => (Style::Yellow, "Warning"),
        };
        console.error_line(style, &format!("{label}: {}", diagnostic.message));
    }
    if parsed
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == DiagnosticKind::Error)
    {
        return exit(1);
    }
    timings.time("parseArgs", TimingLabel::Main);
    if parsed.version {
        console.log(environment.app_config().version());
        return exit(0);
    }
    if let Some(input) = parsed
        .export_session
        .as_deref()
        .filter(|path| !path.is_empty())
    {
        let code = commands::export::run_export(
            &console,
            &environment,
            input,
            parsed.messages.first().map(String::as_str),
        )
        .await;
        return exit(code);
    }
    let app_mode = resolve_app_mode(
        &parsed,
        environment.stdin_is_tty(),
        environment.stdout_is_tty(),
    );
    if app_mode != AppMode::Interactive && !is_plain_runtime_metadata_command(&parsed) {
        io.output.take_over_stdout();
    }
    if app_mode == AppMode::Rpc && !parsed.file_args.is_empty() {
        return fail(
            &console,
            "Error: @file arguments are not supported in RPC mode",
        );
    }
    if let Some(outcome) = validate_session_flags(&parsed, &console) {
        return outcome;
    }
    let wants_metadata = parsed.help || parsed.list_models.is_some();
    let app = environment.app_config().app_name().to_owned();
    if app_mode == AppMode::Interactive && !wants_metadata {
        return fail(
            &console,
            &format!(
                "Error: Interactive mode is not supported yet. Use \"{app} -p <prompt>\", \"{app} --mode json\" or \"{app} --mode rpc\"."
            ),
        );
    }
    if parsed.resume {
        return fail(
            &console,
            &format!(
                "Error: --resume needs the interactive session picker, which {app} does not support yet. Use --continue, or --session <path|id>."
            ),
        );
    }
    let startup_settings = match SettingsManager::create(
        &environment,
        Some(&agent_dir),
        SettingsManagerCreateOptions::default(),
    ) {
        Ok(settings) => Mutex::new(settings),
        Err(failure) => return fail(&console, &format!("Error: {failure}")),
    };
    let startup_settings_diagnostics = collect_settings_diagnostics(&startup_settings);
    let (default_project_trust, session_dir_setting) = {
        let settings = startup_settings.lock();
        (
            DefaultProjectTrust::parse(settings.get_default_project_trust())
                .unwrap_or(DefaultProjectTrust::Ask),
            settings.get_session_dir().ok().flatten(),
        )
    };
    let assets = match PackageAssets::new(PackageLayout::Node(&package_dir), &environment) {
        Ok(assets) => assets,
        Err(failure) => return fail(&console, &format!("Error: {failure}")),
    };
    let docs = PromptDocsPaths {
        readme: assets.readme_path().to_string_lossy().into_owned(),
        docs: assets.docs_path().to_string_lossy().into_owned(),
        examples: assets.examples_path().to_string_lossy().into_owned(),
    };
    let parsed = Arc::new(parsed);
    let context = FactoryContext {
        parsed: parsed.clone(),
        docs: docs.clone(),
        limiter: Arc::new(CodemodeWorkerLimiter::new()),
        default_project_trust,
        mode: extension_mode(if wants_metadata && app_mode == AppMode::Interactive {
            AppMode::Print
        } else {
            app_mode
        }),
        startup_environment: environment.clone(),
        trust_by_cwd: Arc::default(),
    };
    if wants_metadata {
        return run_help_or_list_models(
            &parsed,
            &console,
            &io,
            &environment,
            &agent_dir,
            &context,
            startup_settings_diagnostics,
        )
        .await;
    }

    let session_dir = match (
        parsed.session_dir.as_deref().filter(|dir| !dir.is_empty()),
        environment
            .env(ENV_SESSION_DIR)
            .filter(|dir| !dir.is_empty()),
    ) {
        (Some(dir), _) => expand_tilde_path(Path::new(dir), &environment).ok(),
        (None, Some(dir)) => expand_tilde_path(Path::new(&dir), &environment).ok(),
        (None, None) => session_dir_setting,
    };
    let (mut session_manager, _forked_file) = match create_session_manager(SessionRequest {
        parsed: &parsed,
        environment: &environment,
        session_dir: session_dir.as_deref(),
        console: &console,
        read_line: io.read_line,
    })
    .await
    {
        Ok(manager) => manager,
        Err(code) => return exit(code),
    };
    timings.time("createSessionManager", TimingLabel::Main);
    if let Some(issue) = get_missing_session_cwd_issue(&*session_manager, &environment) {
        return fail(&console, &missing_cwd_error(issue));
    }
    let mut session_name = None;
    if let Some(name) = parsed.name.as_deref() {
        match normalize_session_name(name) {
            Some(name) => session_name = Some(name.to_owned()),
            None => return fail(&console, "Error: --name requires a non-empty value"),
        }
    }
    let cwd = session_manager.get_cwd().to_owned();
    let startup_environment = environment.clone();
    let environment = environment.with_cwd(&cwd);
    if let Some(name) = &session_name
        && let Err(failure) = session_manager.append_session_info(name)
    {
        return fail(&console, &format!("Error: {failure}"));
    }

    let factory = runtime_factory(environment.clone(), context, io.detached_children.clone());
    let session_manager = Arc::new(Mutex::new(session_manager));
    timings.time("createRuntime", TimingLabel::Main);
    let runtime = match create_agent_session_runtime(
        environment.clone(),
        factory,
        CreateAgentSessionRuntimeOptions {
            cwd,
            agent_dir,
            session_manager: session_manager.clone(),
            session_start_event: None,
            project_trust_context: None,
        },
    )
    .await
    {
        Ok(runtime) => runtime,
        Err(failure) => {
            let message = failure.to_string();
            return fail(&console, &format!("Error: {message}"));
        }
    };
    timings.time("createAgentSessionRuntime", TimingLabel::Main);

    let startup_diagnostics = deduplicate_diagnostics(
        startup_settings_diagnostics
            .into_iter()
            .chain(runtime.take_unreported_diagnostics())
            .collect(),
    );
    let has_runtime_errors = runtime
        .diagnostics()
        .iter()
        .any(|diagnostic| diagnostic.kind == RuntimeDiagnosticKind::Error);

    let stdin_content = if app_mode == AppMode::Rpc {
        None
    } else {
        (io.stdin)()
            .await
            .map(|text| trim_js(&text).to_owned())
            .filter(|text| !text.is_empty())
    };
    timings.time("readPipedStdin", TimingLabel::Main);
    let mut parsed = (*parsed).clone();
    let mut file_text = None;
    let mut file_images: Option<Vec<ImageContent>> = None;
    if !parsed.file_args.is_empty() {
        match process_file_arguments(&parsed.file_args, &startup_environment, false).await {
            Ok(processed) => {
                file_text = Some(processed.text);
                file_images = Some(processed.images);
            }
            Err(message) => {
                runtime.dispose().await;
                return fail(&console, &format!("Error: {message}"));
            }
        }
    }
    let message = build_initial_message(InitialMessageInput {
        parsed: &mut parsed,
        file_text: file_text.as_deref(),
        file_images,
        stdin_content: stdin_content.as_deref(),
    });
    timings.time("prepareInitialMessage", TimingLabel::Main);
    timings.time("resolveModelScope", TimingLabel::Main);

    let mut startup_diagnostics = startup_diagnostics;
    if runtime.session().model().is_none()
        && let Some(message) = runtime.model_fallback_message()
    {
        startup_diagnostics.push(warning(message));
    }
    let _ = write_diagnostics_to_stderr(&io.output, &startup_diagnostics);
    if let Some(message) = extra_ca_warning(&environment) {
        console.error_line(Style::Yellow, &message);
    }
    if has_runtime_errors {
        if runtime
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message.contains(EXTENSION_LOAD_FAILURE_FRAGMENT))
        {
            console.error_line(
                Style::Yellow,
                &format!("Hint: Start without extensions using \"{app} -ne\"."),
            );
        }
        runtime.dispose().await;
        return exit(1);
    }
    timings.time("createAgentSession", TimingLabel::Main);
    if environment.product_env().startup_benchmark() {
        runtime.dispose().await;
        return fail(
            &console,
            &format!("Error: {ENV_STARTUP_BENCHMARK} only supports interactive mode"),
        );
    }

    if app_mode != AppMode::Rpc && runtime.session().model().is_none() {
        let has_prompt = message.initial_message.is_some() || !parsed.messages.is_empty();
        runtime.dispose().await;
        if !has_prompt {
            return exit(0);
        }
        console.error(&format_no_api_key_found_message(
            "unknown",
            Path::new(&docs.docs),
        ));
        return exit(1);
    }
    if app_mode == AppMode::Rpc {
        start_catalog_refresh(&runtime, &environment);
        print_timings();
        let exit_code = run_rpc_mode(
            &runtime,
            RpcModeIo {
                output: io.output,
                process: io.process,
                input: (io.rpc_input)(),
            },
        )
        .await;
        return exit(exit_code);
    }
    print_timings();
    let exit_code = run_print_mode(
        &runtime,
        PrintModeIo {
            output: io.output,
            process: io.process,
        },
        PrintModeOptions {
            mode: to_print_output_mode(app_mode),
            messages: parsed.messages,
            initial_message: message.initial_message,
            initial_images: message.initial_images,
        },
    )
    .await;
    exit(exit_code)
}

fn serve_supported_args(parsed: &Args) -> bool {
    parsed.diagnostics.is_empty()
        && parsed.fork.is_none()
        && !parsed.resume
        && !parsed.offline
        && parsed.models.is_none()
        && parsed.extensions.is_none()
        && parsed.skills.is_none()
        && parsed.prompt_templates.is_none()
        && parsed.themes.is_none()
        && parsed.use_theme.is_none()
        && parsed.tui_mode.is_none()
        && parsed.project_trust_override.is_none()
        && parsed.unknown_flags.is_empty()
        && parsed.file_args.is_empty()
        && parsed.provider.is_none()
        && parsed.api_key.is_none()
}

struct DiscardSink;

impl crate::core::output_guard::OutputSink for DiscardSink {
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

pub struct ServeRuntimeRequest {
    pub argv: Vec<String>,
    pub environment: SessionEnvironment,
    pub package_dir: PathBuf,
    pub limiter: Arc<CodemodeWorkerLimiter>,
    pub detached_children: Arc<DetachedChildTracker>,
}

/// Builds the runtime of one `pixy serve` session. It takes the argument sets `run_entry` handles
/// in RPC mode, but reports why it cannot start instead of handing the call to the original.
pub async fn create_serve_runtime(
    request: ServeRuntimeRequest,
) -> Result<AgentSessionRuntime, String> {
    let ServeRuntimeRequest {
        argv,
        mut environment,
        package_dir,
        limiter,
        detached_children,
    } = request;
    let agent_dir_arg = apply_agent_dir_arg(&argv, &mut environment).map_err(|e| e.to_string())?;
    let parsed = parse_args(&agent_dir_arg.args);
    let (environment, agent_dir) = normalize_environment(parsed.offline, environment)
        .map_err(|()| "Cannot resolve the agent directory".to_owned())?;
    if !serve_supported_args(&parsed) {
        return Err("These session options are not supported by pixy serve".to_owned());
    }
    let assets = PackageAssets::new(PackageLayout::Node(&package_dir), &environment)
        .map_err(|e| e.to_string())?;
    let docs = PromptDocsPaths {
        readme: assets.readme_path().to_string_lossy().into_owned(),
        docs: assets.docs_path().to_string_lossy().into_owned(),
        examples: assets.examples_path().to_string_lossy().into_owned(),
    };
    let prepared = {
        let environment = environment.clone();
        let agent_dir = agent_dir.clone();
        let parsed = parsed.clone();
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            handle.block_on(async move {
                let startup_settings = SettingsManager::create(
                    &environment,
                    Some(&agent_dir),
                    SettingsManagerCreateOptions::default(),
                )
                .map_err(|e| e.to_string())?;
                let default_project_trust =
                    DefaultProjectTrust::parse(startup_settings.get_default_project_trust())
                        .unwrap_or(DefaultProjectTrust::Ask);
                let session_name = match parsed.name.as_deref() {
                    Some(name) => match normalize_session_name(name) {
                        Some(name) => Some(name.to_owned()),
                        None => return Err("The session could not be created or opened".to_owned()),
                    },
                    None => None,
                };
                let Some(session_dir) =
                    resolve_session_dir(parsed.session_dir.as_deref(), &environment, &agent_dir)
                else {
                    return Err("The session directory could not be resolved".to_owned());
                };
                let console = Console::new(OutputGuard::new(Arc::new(DiscardSink)), &environment);
                let Ok((session_manager, _forked)) = create_session_manager(SessionRequest {
                    parsed: &parsed,
                    environment: &environment,
                    session_dir: session_dir.as_deref(),
                    console: &console,
                    read_line: Box::new(|| Box::pin(async { None })),
                })
                .await
                else {
                    return Err("The session could not be created or opened".to_owned());
                };
                if get_missing_session_cwd_issue(&*session_manager, &environment).is_some() {
                    return Err("The session could not be created or opened".to_owned());
                }
                let cwd = session_manager.get_cwd().to_owned();
                let environment = environment.with_cwd(&cwd);
                if has_trust_requiring_project_resources(&environment, &cwd) {
                    return Err(
                        "The project has resources that need trust, which pixy serve cannot ask for"
                            .to_owned(),
                    );
                }
                let snapshot = SessionFileSnapshot::take(&*session_manager);
                Ok((
                    default_project_trust,
                    session_manager,
                    session_name,
                    cwd,
                    snapshot,
                ))
            })
        })
        .await
        .map_err(|e| e.to_string())??
    };
    let (default_project_trust, session_manager, session_name, cwd, snapshot) = prepared;
    let environment = environment.with_cwd(&cwd);
    let runtime_environment = environment.clone();
    let parsed = Arc::new(parsed);
    let context = FactoryContext {
        parsed: parsed.clone(),
        docs,
        limiter,
        default_project_trust,
        mode: ExtensionMode::Rpc,
        startup_environment: environment.clone(),
        trust_by_cwd: Arc::default(),
    };
    let factory = runtime_factory(environment.clone(), context, detached_children);
    let session_manager = Arc::new(Mutex::new(session_manager));
    let runtime = match create_agent_session_runtime(
        environment,
        factory,
        CreateAgentSessionRuntimeOptions {
            cwd,
            agent_dir,
            session_manager: session_manager.clone(),
            session_start_event: None,
            project_trust_context: None,
        },
    )
    .await
    {
        Ok(runtime) => runtime,
        Err(error) => {
            restore_blocking(snapshot, session_manager).await;
            return Err(error.to_string());
        }
    };
    let problem = if let Some(error) = runtime.diagnostics().into_iter().find(|diagnostic| {
        diagnostic.kind == crate::core::agent_session_services::RuntimeDiagnosticKind::Error
    }) {
        Some(error.message)
    } else if runtime.session().model().is_none() {
        Some("No model is available for the session".to_owned())
    } else if let Some(name) = session_name
        && session_manager.lock().append_session_info(&name).is_err()
    {
        Some("The session name could not be saved".to_owned())
    } else {
        None
    };
    if let Some(message) = problem {
        runtime.dispose().await;
        restore_blocking(snapshot, session_manager).await;
        return Err(message);
    }
    start_catalog_refresh(&runtime, &runtime_environment);
    Ok(runtime)
}

#[cfg(test)]
mod environment_tests {
    use super::*;

    #[test]
    fn offline_argument_writes_the_effective_environment_and_snapshot() {
        let cwd = tempfile::tempdir().unwrap();
        let environment =
            SessionEnvironment::new(cwd.path(), cwd.path(), |_| None).with_env_snapshot([]);
        assert!(!environment.product_env().offline().is_present());

        let (environment, _) = normalize_environment(true, environment).unwrap();
        let product = environment.product_env();
        assert!(product.offline().is_enabled());
        assert!(product.skip_version_check());
        let snapshot: HashMap<_, _> = environment.env_snapshot().unwrap().into_iter().collect();
        for key in [ENV_OFFLINE, ENV_SKIP_VERSION_CHECK] {
            assert_eq!(snapshot.get(key).map(String::as_str), Some("1"));
        }
    }
}
