use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_ai::types::ImageContent;
use tokio::io::AsyncRead;

use crate::{
    cli::{
        agent_dir_arg::apply_agent_dir_arg,
        args::{Args, normalize_session_name, parse_args},
        initial_message::{InitialMessageInput, build_initial_message},
    },
    config::{ENV_SESSION_DIR, PackageAssets, PackageLayout, expand_tilde_path},
    core::{
        agent_session_runtime::{
            AgentSessionRuntime, AgentSessionRuntimeServices, CreateAgentSessionRuntimeFactory,
            CreateAgentSessionRuntimeOptions, CreateAgentSessionRuntimeResult, RuntimeFactoryError,
            SwitchPreflight, create_agent_session_runtime,
        },
        agent_session_services::{
            AgentSessionServices, CreateAgentSessionServicesOptions, create_agent_session_services,
        },
        extensions::{ExtensionMode, ProjectTrustContext},
        model_resolver::{ResolveCliModelOptions, resolve_cli_model},
        output_guard::OutputGuard,
        project_trust::{
            DefaultProjectTrust, ResolveProjectTrustedOptions, resolve_project_trusted,
        },
        resource_loader::{DefaultResourceLoaderOptions, InlineExtension, ResourceLoader},
        sdk::{CreateAgentSessionOptions, NoTools, create_agent_session},
        session_cwd::get_missing_session_cwd_issue,
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager, SessionStorage},
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
        system_prompt::PromptDocsPaths,
        trust_manager::{ProjectTrustStore, has_trust_requiring_project_resources},
    },
    extensions::{built_in_extensions_with, codemode::execute::CodemodeWorkerLimiter},
    main::{AppMode, StartupMode, resolve_startup_mode, to_print_output_mode},
    modes::{
        print_mode::{PrintModeIo, PrintModeOptions, PrintModeProcess, run_print_mode},
        rpc::rpc_mode::{RpcModeIo, run_rpc_mode},
    },
    utils::{shell::DetachedChildTracker, text::trim_js},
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

fn supported_args(parsed: &Args) -> bool {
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

fn is_session_path(argument: &str) -> bool {
    argument.contains('/') || argument.contains('\\') || argument.ends_with(".jsonl")
}

async fn resolve_session_path(
    argument: &str,
    environment: &SessionEnvironment,
    session_dir: Option<&Path>,
) -> Option<PathBuf> {
    if is_session_path(argument) {
        return crate::utils::paths::resolve_path(Path::new(argument), environment).ok();
    }
    if let Ok(Some(path)) = SessionManager::find_by_id(environment, argument, session_dir) {
        return Some(path);
    }
    let local = SessionManager::list(environment, session_dir, None, None)
        .await
        .ok()?;
    local
        .into_iter()
        .find(|session| session.id.starts_with(argument))
        .map(|session| session.path)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

async fn create_session_manager(
    parsed: &Args,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Option<(SessionManager, Option<String>)> {
    let name = match parsed.name.as_deref() {
        Some(name) => Some(normalize_session_name(name)?.to_owned()),
        None => None,
    };
    let new_options = || NewSessionOptions {
        id: parsed.session_id.clone(),
        ..Default::default()
    };
    if parsed.no_session {
        let manager = SessionManager::in_memory(environment, new_options(), Vec::new()).ok()?;
        return Some((manager, name));
    }
    let session_dir = match non_empty(parsed.session_dir.as_deref()) {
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
    };
    let session_dir = session_dir.as_deref();
    let manager = if let Some(session) = parsed.session.as_deref().filter(|id| !id.is_empty()) {
        let path = resolve_session_path(session, environment, session_dir).await?;
        SessionManager::open(environment, &path, session_dir, None).ok()?
    } else if parsed.continue_session {
        SessionManager::continue_recent(environment, session_dir).ok()?
    } else if let Some(id) = parsed.session_id.as_deref() {
        match SessionManager::find_by_id(environment, id, session_dir).ok()? {
            Some(path) => SessionManager::open(environment, &path, session_dir, None).ok()?,
            None => return None,
        }
    } else {
        SessionManager::create(environment, session_dir, new_options()).ok()?
    };
    if get_missing_session_cwd_issue(&manager, environment).is_some() {
        return None;
    }
    Some((manager, name))
}

fn is_truthy_flag(value: Option<String>) -> bool {
    value.is_some_and(|value| {
        value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
    })
}

fn extension_mode(mode: AppMode) -> ExtensionMode {
    match mode {
        AppMode::Rpc => ExtensionMode::Rpc,
        AppMode::Json => ExtensionMode::Json,
        _ => ExtensionMode::Print,
    }
}

async fn project_trusted_for(
    environment: &SessionEnvironment,
    agent_dir: &Path,
    cwd: &Path,
    default_project_trust: DefaultProjectTrust,
    mode: ExtensionMode,
) -> Result<bool, RuntimeFactoryError> {
    let trust_store = ProjectTrustStore::new(environment, agent_dir);
    let trusted = resolve_project_trusted(ResolveProjectTrustedOptions {
        environment,
        cwd: cwd.to_owned(),
        trust_store: &trust_store,
        trust_override: None,
        default_project_trust: Some(default_project_trust),
        runner: None,
        project_trust_context: ProjectTrustContext {
            cwd: cwd.to_owned(),
            mode,
            ui: None,
        },
        on_extension_error: None,
    })
    .await?;
    Ok(trusted)
}

#[derive(Clone)]
struct FactoryContext {
    parsed: Arc<Args>,
    docs: PromptDocsPaths,
    limiter: Arc<CodemodeWorkerLimiter>,
    default_project_trust: DefaultProjectTrust,
    mode: ExtensionMode,
}

async fn load_services(
    environment: &SessionEnvironment,
    agent_dir: &Path,
    cwd: &Path,
    context: &FactoryContext,
) -> Result<AgentSessionServices, RuntimeFactoryError> {
    let project_trusted = project_trusted_for(
        environment,
        agent_dir,
        cwd,
        context.default_project_trust,
        context.mode,
    )
    .await?;
    let settings_manager = Arc::new(Mutex::new(SettingsManager::create(
        environment,
        Some(agent_dir),
        SettingsManagerCreateOptions { project_trusted },
    )?));
    let extension_factories = built_in_extensions_with(
        context.limiter.clone(),
        Some(
            std::path::Path::new(&context.docs.docs)
                .join("codemode.md")
                .to_string_lossy()
                .into_owned(),
        ),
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
    let parsed = &context.parsed;
    let services = create_agent_session_services(
        environment,
        CreateAgentSessionServicesOptions {
            cwd: cwd.to_owned(),
            agent_dir: Some(agent_dir.to_owned()),
            settings_manager: Some(settings_manager),
            resource_loader_options: DefaultResourceLoaderOptions {
                no_extensions: parsed.no_extensions,
                disabled_builtin_extensions: if parsed.no_mcp {
                    vec!["mcp".to_owned()]
                } else {
                    Vec::new()
                },
                no_skills: parsed.no_skills,
                no_prompt_templates: parsed.no_prompt_templates,
                no_themes: parsed.no_themes,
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
    Ok(services)
}

const NEEDS_ORIGINAL: &str = "Project or user extensions need the original runtime";

fn switch_preflight(
    environment: SessionEnvironment,
    agent_dir: PathBuf,
    context: FactoryContext,
) -> SwitchPreflight {
    Arc::new(move |cwd: PathBuf| {
        let environment = environment.clone().with_cwd(&cwd);
        let agent_dir = agent_dir.clone();
        let context = context.clone();
        Box::pin(async move {
            let services = load_services(&environment, &agent_dir, &cwd, &context).await?;
            if services
                .resource_loader
                .get_extensions()
                .requires_original()
            {
                return Err(NEEDS_ORIGINAL.into());
            }
            Ok(())
        })
    })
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
            let is_initial = options.session_start_event.is_none();
            let services =
                load_services(&environment, &options.agent_dir, &options.cwd, &context).await?;
            let runtime_services = AgentSessionRuntimeServices::from(&services);
            let mut diagnostics = services.diagnostics.clone();
            let loaded = services.resource_loader.get_extensions();
            if loaded.requires_original() || (is_initial && !loaded.errors.is_empty()) {
                return Err(NEEDS_ORIGINAL.into());
            }
            for load_error in &loaded.errors {
                diagnostics.push(
                    crate::core::agent_session_services::AgentSessionRuntimeDiagnostic {
                        kind: crate::core::agent_session_services::RuntimeDiagnosticKind::Error,
                        message: format!(
                            "Failed to load extension \"{}\": {}",
                            load_error.path.display(),
                            load_error.error
                        ),
                    },
                );
            }
            for warning in &loaded.warnings {
                diagnostics.push(
                    crate::core::agent_session_services::AgentSessionRuntimeDiagnostic {
                        kind: crate::core::agent_session_services::RuntimeDiagnosticKind::Warning,
                        message: format!(
                            "Extension package \"{}\": {}",
                            warning.path.display(),
                            warning.warning
                        ),
                    },
                );
            }
            let mut model = None;
            let mut thinking_level = parsed.thinking;
            let mut cli_thinking_from_model = false;
            if parsed.model.is_some() {
                let resolved = resolve_cli_model(
                    &services.model_runtime,
                    ResolveCliModelOptions {
                        cli_provider: parsed.provider.as_deref(),
                        cli_model: parsed.model.as_deref(),
                        cli_thinking: parsed.thinking,
                        inline_api_key: parsed.api_key.is_some(),
                    },
                );
                match resolved {
                    Ok(Some(resolved)) => {
                        if let Some(warning) = resolved.warning {
                            diagnostics.push(crate::core::agent_session_services::AgentSessionRuntimeDiagnostic {
                                kind: crate::core::agent_session_services::RuntimeDiagnosticKind::Warning,
                                message: warning,
                            });
                        }
                        model = Some(resolved.model.model.clone());
                        if parsed.thinking.is_none() && resolved.thinking_level.is_some() {
                            thinking_level = resolved.thinking_level;
                            cli_thinking_from_model = true;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => diagnostics.push(
                        crate::core::agent_session_services::AgentSessionRuntimeDiagnostic {
                            kind: crate::core::agent_session_services::RuntimeDiagnosticKind::Error,
                            message: error.to_string(),
                        },
                    ),
                }
            }
            let settings_errors = services.settings_manager.lock().drain_errors();
            if !settings_errors.is_empty() {
                diagnostics.push(
                    crate::core::agent_session_services::AgentSessionRuntimeDiagnostic {
                        kind: crate::core::agent_session_services::RuntimeDiagnosticKind::Error,
                        message: "Invalid settings".to_owned(),
                    },
                );
            }
            let enabled_models_configured = services
                .settings_manager
                .lock()
                .get_enabled_models()
                .is_some_and(|models| !models.is_empty());
            if enabled_models_configured {
                diagnostics.push(
                    crate::core::agent_session_services::AgentSessionRuntimeDiagnostic {
                        kind: crate::core::agent_session_services::RuntimeDiagnosticKind::Error,
                        message: "Scoped models are not supported by this entry".to_owned(),
                    },
                );
            }
            let no_tools = if parsed.no_tools {
                Some(NoTools::All)
            } else if parsed.no_builtin_tools {
                Some(NoTools::Builtin)
            } else {
                None
            };
            let created = create_agent_session(
                &environment,
                CreateAgentSessionOptions {
                    cwd: Some(services.cwd),
                    agent_dir: Some(services.agent_dir),
                    model_runtime: Some(services.model_runtime),
                    model,
                    thinking_level,
                    no_tools,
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
                && (parsed.thinking.is_some() || cli_thinking_from_model)
            {
                created
                    .session
                    .set_thinking_level(created.session.thinking_level());
            }
            if let Some(message) = &created.model_fallback_message
                && created.session.model().is_some()
            {
                diagnostics.push(
                    crate::core::agent_session_services::AgentSessionRuntimeDiagnostic {
                        kind: crate::core::agent_session_services::RuntimeDiagnosticKind::Warning,
                        message: message.clone(),
                    },
                );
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

struct SessionFileSnapshot {
    path: Option<PathBuf>,
    bytes: Option<Vec<u8>>,
}

impl SessionFileSnapshot {
    fn take(manager: &SessionManager) -> Self {
        let path = manager.get_session_file().map(Path::to_owned);
        let bytes = path.as_deref().and_then(|path| std::fs::read(path).ok());
        let unreadable = bytes.is_none() && path.as_deref().is_some_and(Path::exists);
        Self {
            path: path.filter(|_| !unreadable),
            bytes,
        }
    }

    fn restore(&self, manager: &SessionManager) {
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

async fn finish_unstarted(
    runtime: &AgentSessionRuntime,
    snapshot: &SessionFileSnapshot,
    manager: &Mutex<SessionManager>,
) -> EntryOutcome {
    runtime.dispose().await;
    snapshot.restore(&manager.lock());
    EntryOutcome::Original
}

/// Runs print, JSON and RPC mode for the argument sets this port handles. It answers
/// `EntryOutcome::Original` before reading stdin or sending any request when the call is not
/// one of them, so the caller can hand the untouched process state to the original.
pub async fn run_entry(request: EntryRequest, io: EntryIo) -> EntryOutcome {
    let EntryRequest {
        argv,
        mut environment,
        package_dir,
    } = request;
    let Ok(agent_dir_arg) = apply_agent_dir_arg(&argv, &mut environment) else {
        return EntryOutcome::Original;
    };
    let Ok(StartupMode::Run(app_mode @ (AppMode::Print | AppMode::Json | AppMode::Rpc))) =
        resolve_startup_mode(&argv, &environment)
    else {
        return EntryOutcome::Original;
    };
    let parsed = parse_args(&agent_dir_arg.args);
    if !supported_args(&parsed) {
        return EntryOutcome::Original;
    }
    let Ok(assets) = PackageAssets::new(PackageLayout::Node(&package_dir), &environment) else {
        return EntryOutcome::Original;
    };
    let docs = PromptDocsPaths {
        readme: assets.readme_path().to_string_lossy().into_owned(),
        docs: assets.docs_path().to_string_lossy().into_owned(),
        examples: assets.examples_path().to_string_lossy().into_owned(),
    };
    let Ok(agent_dir) = crate::config::get_agent_dir(&environment) else {
        return EntryOutcome::Original;
    };
    if is_truthy_flag(environment.env("PI_STARTUP_BENCHMARK")) {
        return EntryOutcome::Original;
    }
    let Ok(startup_settings) = SettingsManager::create(
        &environment,
        Some(&agent_dir),
        SettingsManagerCreateOptions::default(),
    ) else {
        return EntryOutcome::Original;
    };
    if startup_settings
        .get_global_settings()
        .get("httpProxy")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|proxy| !trim_js(proxy).is_empty())
    {
        return EntryOutcome::Original;
    }
    let default_project_trust =
        DefaultProjectTrust::parse(startup_settings.get_default_project_trust())
            .unwrap_or(DefaultProjectTrust::Ask);
    let Some((session_manager, session_name)) =
        create_session_manager(&parsed, &environment, &agent_dir).await
    else {
        return EntryOutcome::Original;
    };
    let cwd = session_manager.get_cwd().to_owned();
    let environment = environment.with_cwd(&cwd);
    if has_trust_requiring_project_resources(&environment, &cwd) {
        return EntryOutcome::Original;
    }

    let parsed = Arc::new(parsed);
    let context = FactoryContext {
        parsed: parsed.clone(),
        docs,
        limiter: Arc::new(CodemodeWorkerLimiter::new()),
        default_project_trust,
        mode: extension_mode(app_mode),
    };
    let preflight = switch_preflight(environment.clone(), agent_dir.clone(), context.clone());
    let factory = runtime_factory(environment.clone(), context, io.detached_children.clone());
    let snapshot = SessionFileSnapshot::take(&session_manager);
    let session_manager = Arc::new(Mutex::new(session_manager));
    let Ok(runtime) = create_agent_session_runtime(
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
    else {
        snapshot.restore(&session_manager.lock());
        return EntryOutcome::Original;
    };
    runtime.set_switch_preflight(Some(preflight));
    if !runtime.diagnostics().is_empty() || runtime.session().model().is_none() {
        return finish_unstarted(&runtime, &snapshot, &session_manager).await;
    }
    if let Some(name) = session_name
        && session_manager.lock().append_session_info(&name).is_err()
    {
        return finish_unstarted(&runtime, &snapshot, &session_manager).await;
    }

    io.output.take_over_stdout();
    if app_mode == AppMode::Rpc {
        let exit_code = run_rpc_mode(
            &runtime,
            RpcModeIo {
                output: io.output,
                process: io.process,
                input: (io.rpc_input)(),
            },
        )
        .await;
        return EntryOutcome::Exit(exit_code);
    }
    let stdin_content = (io.stdin)()
        .await
        .map(|text| trim_js(&text).to_owned())
        .filter(|text| !text.is_empty());
    let mut parsed = (*parsed).clone();
    let message = build_initial_message(InitialMessageInput {
        parsed: &mut parsed,
        file_text: None,
        file_images: None::<Vec<ImageContent>>,
        stdin_content: stdin_content.as_deref(),
    });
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
    EntryOutcome::Exit(exit_code)
}
