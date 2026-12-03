pub mod commands;
pub mod console;
pub mod entry;
pub mod session_select;

use std::io;

use crate::{
    cli::{
        agent_dir_arg::apply_agent_dir_arg,
        args::{Args, DiagnosticKind, Mode, parse_args},
    },
    core::{session_environment::SessionEnvironment, session_manager::assert_valid_session_id},
};

pub const DELETED_CWD_MESSAGE: &str = "The current working directory no longer exists. Change to an existing directory and try again.";

/// The working directory read at startup: `None` when it was deleted, which gets
/// [`DELETED_CWD_MESSAGE`]; any other failure is returned unchanged.
pub fn startup_cwd(
    read: std::io::Result<std::path::PathBuf>,
) -> std::io::Result<Option<std::path::PathBuf>> {
    match read {
        Ok(cwd) => Ok(Some(cwd)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppMode {
    Rpc,
    Json,
    Print,
    Interactive,
}

pub fn resolve_app_mode(parsed: &Args, stdin_is_tty: bool, stdout_is_tty: bool) -> AppMode {
    match parsed.mode {
        Some(Mode::Rpc) => AppMode::Rpc,
        Some(Mode::Json) => AppMode::Json,
        _ if parsed.print || !stdin_is_tty || !stdout_is_tty => AppMode::Print,
        _ => AppMode::Interactive,
    }
}

pub fn to_print_output_mode(mode: AppMode) -> Mode {
    if mode == AppMode::Json {
        Mode::Json
    } else {
        Mode::Text
    }
}

pub fn is_plain_runtime_metadata_command(parsed: &Args) -> bool {
    !parsed.print && parsed.mode.is_none() && (parsed.help || parsed.list_models.is_some())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManagementCommand {
    Auth,
    Install,
    Remove,
    Update,
    List,
    Config,
    Mcp,
}

impl ManagementCommand {
    fn parse(arg: &str) -> Option<Self> {
        match arg {
            "auth" => Some(Self::Auth),
            "install" => Some(Self::Install),
            "remove" | "uninstall" => Some(Self::Remove),
            "update" => Some(Self::Update),
            "list" => Some(Self::List),
            "config" => Some(Self::Config),
            "mcp" => Some(Self::Mcp),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartupMode {
    Management(ManagementCommand),
    InvalidArgs,
    Version,
    Export,
    Help,
    ListModels,
    Run(AppMode),
}

pub fn resolve_startup_mode(
    argv: &[impl AsRef<str>],
    environment: &SessionEnvironment,
) -> io::Result<StartupMode> {
    let args = apply_agent_dir_arg(argv, &mut environment.clone())?.args;
    if let Some(command) = args.first().and_then(|arg| ManagementCommand::parse(arg)) {
        return Ok(StartupMode::Management(command));
    }
    let parsed = parse_args(&args);
    let app_mode = resolve_app_mode(
        &parsed,
        environment.stdin_is_tty(),
        environment.stdout_is_tty(),
    );
    let invalid_args = parsed
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == DiagnosticKind::Error);
    let mode = if invalid_args {
        StartupMode::InvalidArgs
    } else if parsed.version {
        StartupMode::Version
    } else if parsed
        .export_session
        .as_ref()
        .is_some_and(|path| !path.is_empty())
    {
        StartupMode::Export
    } else if (app_mode == AppMode::Rpc && !parsed.file_args.is_empty())
        || !session_flags_valid(&parsed)
    {
        StartupMode::InvalidArgs
    } else if parsed.help {
        StartupMode::Help
    } else if parsed.list_models.is_some() {
        StartupMode::ListModels
    } else {
        StartupMode::Run(app_mode)
    };
    Ok(mode)
}

fn session_flags_valid(parsed: &Args) -> bool {
    let selects_session = parsed
        .session
        .as_ref()
        .is_some_and(|session| !session.is_empty())
        || parsed.continue_session
        || parsed.resume;
    let forks = parsed.fork.as_ref().is_some_and(|fork| !fork.is_empty());
    if forks && (selects_session || parsed.no_session) {
        return false;
    }
    parsed
        .session_id
        .as_ref()
        .is_none_or(|id| !selects_session && assert_valid_session_id(id).is_ok())
}
