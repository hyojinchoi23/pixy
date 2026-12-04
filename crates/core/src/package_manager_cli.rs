use std::path::Path;

use pixy_ai::auth::types::AuthErrorKind;
use pixy_identity::{
    CLI_UPDATE_SELF_DESCRIPTION, CLI_UPDATE_SELF_TARGET, CLI_UPDATE_TARGETS_USAGE,
};
use tokio_util::sync::CancellationToken;

use crate::{
    core::{
        model_runtime::{
            CatalogRefreshOptions, CreateModelRuntimeOptions, ModelRuntime, ModelsPath,
        },
        package_manager::{DefaultPackageManager, PackageManagerOptions, ParsedSource},
        session_environment::SessionEnvironment,
        source_info::SourceScope,
    },
    core::{
        settings_manager::{SettingsManager, SettingsScope},
        trust_manager::ProjectTrustStore,
    },
    main::console::{Console, Style},
};

pub mod command_settings;
pub mod config;

use command_settings::{CommandSettingsOptions, create_command_settings};

pub type SharedSettings = std::sync::Arc<parking_lot::Mutex<SettingsManager>>;

pub fn report_settings_errors(console: &Console, settings: &SharedSettings, context: &str) {
    let errors = settings.lock().drain_errors();
    for error in errors {
        let scope = match error.scope {
            SettingsScope::Global => "global",
            SettingsScope::Project => "project",
        };
        console.error_line(
            Style::Yellow,
            &format!("Warning ({context}, {scope} settings): {}", error.error),
        );
    }
}

pub fn saved_trust(store: &ProjectTrustStore, cwd: &std::path::Path) -> bool {
    store.get(cwd).ok().flatten() == Some(true)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageCommand {
    Install,
    Remove,
    Update,
    List,
}

impl PackageCommand {
    fn name(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Remove => "remove",
            Self::Update => "update",
            Self::List => "list",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateTarget {
    Models,
    All,
    SelfOnly,
    Extensions(Option<String>),
}

#[derive(Debug)]
pub struct PackageCommandOptions {
    pub command: PackageCommand,
    pub source: Option<String>,
    pub update_target: Option<UpdateTarget>,
    pub show_extensions_skipped_note: bool,
    pub local: bool,
    pub project_trust_override: Option<bool>,
    pub help: bool,
    pub invalid_option: Option<String>,
    pub invalid_argument: Option<String>,
    pub missing_option_value: Option<String>,
    pub conflicting_options: Option<String>,
}

fn usage(app: &str, command: PackageCommand) -> String {
    match command {
        PackageCommand::Install => format!("{app} install <source> [-l] [--approve|--no-approve]"),
        PackageCommand::Remove => format!("{app} remove <source> [-l] [--approve|--no-approve]"),
        PackageCommand::Update => format!(
            "{app} update {CLI_UPDATE_TARGETS_USAGE} [--self|--extensions|--models|--all] [--extension <source>] [--approve|--no-approve] [--force]"
        ),
        PackageCommand::List => format!("{app} list [--approve|--no-approve]"),
    }
}

fn print_help(console: &Console, app: &str, config_dir: &str, command: PackageCommand) {
    let bold = console.out(Style::Bold, "Usage:");
    let usage = usage(app, command);
    let sl = "//";
    let text = match command {
        PackageCommand::Install => format!(
            "{bold}
  {usage}

Install a package and add it to settings.

Options:
  -l, --local       Install project-locally ({config_dir}/settings.json)
  -a, --approve     Trust project-local files for this command
  -na, --no-approve Ignore project-local files for this command

Examples:
  {app} install npm:@foo/bar
  {app} install git:github.com/user/repo
  {app} install git:git@github.com:user/repo
  {app} install https:{sl}github.com/user/repo
  {app} install ssh:{sl}git@github.com/user/repo
  {app} install ./local/path
"
        ),
        PackageCommand::Remove => format!(
            "{bold}
  {usage}

Remove a package and its source from settings.
Alias: {app} uninstall <source> [-l]

Options:
  -l, --local       Remove from project settings ({config_dir}/settings.json)
  -a, --approve     Trust project-local files for this command
  -na, --no-approve Ignore project-local files for this command

Examples:
  {app} remove npm:@foo/bar
  {app} uninstall npm:@foo/bar
"
        ),
        PackageCommand::Update => format!(
            "{bold}
  {usage}

{CLI_UPDATE_SELF_DESCRIPTION}, installed packages, or model catalogs.

Options:
  --self                  {CLI_UPDATE_SELF_DESCRIPTION} only (default when no target is given)
  --extensions            Update installed packages only
  --models                Refresh model catalogs only
  --all                   {CLI_UPDATE_SELF_DESCRIPTION} and installed packages
  --extension <source>    Update one package only
  -a, --approve           Trust project-local files for this command
  -na, --no-approve       Ignore project-local files for this command
  --force                 Reinstall {CLI_UPDATE_SELF_TARGET} even if the current version is latest

Short forms:
  {app} update                {CLI_UPDATE_SELF_DESCRIPTION} only
  {app} update --all          {CLI_UPDATE_SELF_DESCRIPTION} and all extensions
  {app} update --models       Refresh model catalogs only
  {app} update <source>       Update one package
  {app} update {CLI_UPDATE_SELF_TARGET}             {CLI_UPDATE_SELF_DESCRIPTION} only (self works as alias to {CLI_UPDATE_SELF_TARGET})
"
        ),
        PackageCommand::List => format!(
            "{bold}
  {usage}

List installed packages from user and project settings.

Options:
  -a, --approve      Trust project-local files for this command
  -na, --no-approve  Ignore project-local files for this command
"
        ),
    };
    console.log(&text);
}

pub fn parse_package_command(args: &[String]) -> Option<PackageCommandOptions> {
    let (raw, rest) = args.split_first()?;
    let command = match raw.as_str() {
        "install" => PackageCommand::Install,
        "remove" | "uninstall" => PackageCommand::Remove,
        "update" => PackageCommand::Update,
        "list" => PackageCommand::List,
        _ => return None,
    };
    let is_update = command == PackageCommand::Update;
    let is_write = matches!(command, PackageCommand::Install | PackageCommand::Remove);
    let mut local = false;
    let mut trust_override = None;
    let mut help = false;
    let mut invalid_option: Option<String> = None;
    let mut invalid_argument: Option<String> = None;
    let mut missing_option_value: Option<String> = None;
    let mut conflicting_options: Option<String> = None;
    let mut source: Option<String> = None;
    let (mut self_flag, mut extensions_flag, mut models_flag, mut all_flag) =
        (false, false, false, false);
    let mut extension_source: Option<String> = None;
    let mut index = 0;
    while index < rest.len() {
        let arg = rest[index].as_str();
        index += 1;
        let reject = |invalid: &mut Option<String>| {
            invalid.get_or_insert_with(|| arg.to_owned());
        };
        match arg {
            "-h" | "--help" => help = true,
            "-l" | "--local" => {
                if is_write {
                    local = true;
                } else {
                    reject(&mut invalid_option);
                }
            }
            "--self" | "--extensions" | "--models" | "--all" | "--force" => {
                if !is_update {
                    reject(&mut invalid_option);
                } else {
                    match arg {
                        "--self" => self_flag = true,
                        "--extensions" => extensions_flag = true,
                        "--models" => models_flag = true,
                        "--all" => all_flag = true,
                        _ => {}
                    }
                }
            }
            "--approve" | "-a" => trust_override = Some(true),
            "--no-approve" | "-na" => trust_override = Some(false),
            "--extension" => {
                if !is_update {
                    reject(&mut invalid_option);
                    continue;
                }
                match rest.get(index).filter(|value| !value.starts_with('-')) {
                    None => {
                        missing_option_value.get_or_insert_with(|| arg.to_owned());
                    }
                    Some(value) => {
                        if extension_source.is_some() {
                            conflicting_options.get_or_insert_with(|| {
                                "--extension can only be provided once".to_owned()
                            });
                        } else {
                            extension_source = Some(value.clone());
                        }
                        index += 1;
                    }
                }
            }
            _ if arg.starts_with('-') => reject(&mut invalid_option),
            _ => {
                if source.is_none() {
                    source = Some(arg.to_owned());
                } else {
                    invalid_argument.get_or_insert_with(|| arg.to_owned());
                }
            }
        }
    }
    let mut update_target = None;
    let mut show_extensions_skipped_note = false;
    if is_update {
        let mut conflict = |message: &str| {
            conflicting_options.get_or_insert_with(|| message.to_owned());
        };
        if all_flag && (self_flag || extensions_flag || models_flag || extension_source.is_some()) {
            conflict(
                "--all cannot be combined with --self, --extensions, --models, or --extension",
            );
        }
        if all_flag && source.is_some() {
            conflict("--all cannot be combined with a positional source");
        }
        if models_flag {
            if self_flag || extensions_flag || all_flag || extension_source.is_some() {
                conflict(
                    "--models cannot be combined with --self, --extensions, --all, or --extension",
                );
            }
            if source.is_some() {
                conflict("--models cannot be combined with a positional source");
            }
            update_target = Some(UpdateTarget::Models);
        } else if let Some(extension) = &extension_source {
            if self_flag || extensions_flag || all_flag {
                conflict("--extension cannot be combined with --self, --extensions, or --all");
            }
            if source.is_some() {
                conflict("--extension cannot be combined with a positional source");
            }
            update_target = Some(UpdateTarget::Extensions(Some(extension.clone())));
        } else if let Some(positional) = &source {
            if matches!(positional.as_str(), "self" | CLI_UPDATE_SELF_TARGET) {
                update_target = Some(if extensions_flag {
                    UpdateTarget::All
                } else {
                    UpdateTarget::SelfOnly
                });
            } else {
                if extensions_flag || self_flag || all_flag {
                    conflict(
                        "positional update targets cannot be combined with --self, --extensions, or --all",
                    );
                }
                update_target = Some(UpdateTarget::Extensions(Some(positional.clone())));
            }
        } else if all_flag || (self_flag && extensions_flag) {
            update_target = Some(UpdateTarget::All);
        } else if self_flag {
            update_target = Some(UpdateTarget::SelfOnly);
        } else if extensions_flag {
            update_target = Some(UpdateTarget::Extensions(None));
        } else {
            update_target = Some(UpdateTarget::SelfOnly);
            show_extensions_skipped_note = true;
        }
    }
    Some(PackageCommandOptions {
        command,
        source,
        update_target,
        show_extensions_skipped_note,
        local,
        project_trust_override: trust_override,
        help,
        invalid_option,
        invalid_argument,
        missing_option_value,
        conflicting_options,
    })
}

async fn refresh_model_catalogs(
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Result<(), String> {
    let signal = CancellationToken::new();
    let timeout = signal.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        timeout.cancel();
    });
    let result = refresh_with_signal(console, environment, agent_dir, signal).await;
    timer.abort();
    result?;
    console.log(&console.out(Style::Green, "Model catalogs refreshed"));
    Ok(())
}

async fn refresh_with_signal(
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
    signal: CancellationToken,
) -> Result<(), String> {
    let mut runtime = ModelRuntime::create(
        environment,
        CreateModelRuntimeOptions {
            auth_path: Some(agent_dir.join("auth.json")),
            models_path: ModelsPath::File(agent_dir.join("models.json")),
            allow_model_network: false,
            signal: Some(signal.clone()),
            ..Default::default()
        },
    )
    .await
    .map_err(|error| error.to_string())?;
    let app = environment.app_config().app_name().to_owned();
    let result = runtime
        .refresh_catalogs(CatalogRefreshOptions {
            force: true,
            signal,
            ..Default::default()
        })
        .await;
    if result.aborted {
        return Err("Model catalog refresh timed out.".to_owned());
    }
    report_catalog_refresh_errors(console, &app, result.errors)
}

/// Stale provider logins only skip that provider's catalog with a warning; any other failure
/// fails the refresh.
pub fn report_catalog_refresh_errors(
    console: &Console,
    app: &str,
    errors: Vec<(String, pixy_ai::auth::types::AuthError)>,
) -> Result<(), String> {
    let mut failures = Vec::new();
    for (provider, error) in errors {
        if error.kind == AuthErrorKind::OAuth {
            console.error(&console.err(
                Style::Yellow,
                &format!(
                    "Warning: skipped model catalog for {provider}: {}\nLog in again with `{app} auth login {provider}` to refresh it.",
                    error.message
                ),
            ));
        } else {
            failures.push(format!("{provider}: {}", error.message));
        }
    }
    if !failures.is_empty() {
        return Err(format!(
            "Could not refresh model catalogs: {}",
            failures.join("; ")
        ));
    }
    Ok(())
}

fn fail(console: &Console, message: &str) -> i32 {
    console.error_line(Style::Red, message);
    1
}

fn fail_with_hint(console: &Console, message: &str, hint: &str) -> i32 {
    console.error_line(Style::Red, message);
    console.error_line(Style::Dim, hint);
    1
}

fn not_supported(console: &Console, what: &str) -> i32 {
    fail(
        console,
        &format!(
            "Error: {what} is not supported yet. Edit the packages list in settings.json instead."
        ),
    )
}

pub struct PackageCommandContext<'a> {
    pub console: &'a Console,
    pub environment: &'a SessionEnvironment,
    pub agent_dir: &'a Path,
}

/// Runs `install`, `remove`, `uninstall`, `update` and `list`. Returns `None` when `args` is not
/// one of them.
pub async fn handle_package_command(
    args: &[String],
    context: PackageCommandContext<'_>,
) -> Option<i32> {
    let options = parse_package_command(args)?;
    let PackageCommandContext {
        console,
        environment,
        agent_dir,
    } = context;
    let app = environment.app_config().app_name().to_owned();
    let config_dir = environment.app_config().config_dir_name().to_owned();
    let command = options.command;
    let usage_line = usage(&app, command);
    if options.help {
        print_help(console, &app, &config_dir, command);
        return Some(0);
    }
    let name = command.name();
    let usage_hint = format!("Usage: {usage_line}");
    if let Some(option) = &options.invalid_option {
        return Some(fail_with_hint(
            console,
            &format!("Unknown option {option} for \"{name}\"."),
            &format!("Use \"{app} --help\" or \"{usage_line}\"."),
        ));
    }
    if let Some(option) = &options.missing_option_value {
        return Some(fail_with_hint(
            console,
            &format!("Missing value for {option}."),
            &usage_hint,
        ));
    }
    if let Some(argument) = &options.invalid_argument {
        return Some(fail_with_hint(
            console,
            &format!("Unexpected argument {argument}."),
            &usage_hint,
        ));
    }
    if let Some(message) = &options.conflicting_options {
        return Some(fail_with_hint(console, message, &usage_hint));
    }
    if matches!(command, PackageCommand::Install | PackageCommand::Remove)
        && options.source.is_none()
    {
        return Some(fail_with_hint(
            console,
            &format!("Missing {name} source."),
            &usage_hint,
        ));
    }
    if options.update_target == Some(UpdateTarget::Models) {
        return Some(
            match refresh_model_catalogs(console, environment, agent_dir).await {
                Ok(()) => 0,
                Err(message) => fail(console, &format!("Error: {message}")),
            },
        );
    }
    Some(run_with_settings(console, environment, agent_dir, options, &app).await)
}

async fn run_with_settings(
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
    options: PackageCommandOptions,
    app: &str,
) -> i32 {
    let command = options.command;
    let writes_project =
        matches!(command, PackageCommand::Install | PackageCommand::Remove) && options.local;
    let settings = match create_command_settings(CommandSettingsOptions {
        environment,
        cwd: environment.cwd(),
        agent_dir,
        trust_override: options.project_trust_override,
        saved_trust_only: command == PackageCommand::Update,
    })
    .await
    {
        Ok(settings) => settings,
        Err(message) => return fail(console, &format!("Error: {message}")),
    };
    for warning in &settings.warnings {
        console.error_line(Style::Yellow, &format!("Warning: {warning}"));
    }
    if !settings.settings.lock().is_project_trusted() && writes_project {
        return fail(
            console,
            "Project is not trusted. Use --approve to modify local package config.",
        );
    }
    report_settings_errors(console, &settings.settings, "package command");
    let manager = DefaultPackageManager::new(PackageManagerOptions {
        environment: environment.clone(),
        cwd: environment.cwd().to_owned(),
        agent_dir: agent_dir.to_owned(),
        settings_manager: settings.settings.clone(),
        builtin_extensions: Vec::new(),
    });
    let result = match command {
        PackageCommand::Install => {
            install(console, environment, &manager, &settings.settings, &options)
        }
        PackageCommand::Remove => remove(console, &manager, &settings.settings, &options),
        PackageCommand::List => list(console, &manager),
        PackageCommand::Update => update(console, environment, &manager, &options, app),
    };
    match result {
        Ok(code) => code,
        Err(message) => fail(console, &format!("Error: {message}")),
    }
}

fn ensure_saved(settings: &SharedSettings) -> Result<(), String> {
    let errors = settings.lock().drain_errors();
    match errors.into_iter().next() {
        Some(failure) => Err(failure.error.to_string()),
        None => Ok(()),
    }
}

fn install(
    console: &Console,
    environment: &SessionEnvironment,
    manager: &DefaultPackageManager,
    settings: &SharedSettings,
    options: &PackageCommandOptions,
) -> Result<i32, String> {
    let source = options.source.as_deref().unwrap_or_default();
    console.log(&console.out(Style::Dim, &format!("Installing {source}...")));
    match manager.parse_source(source) {
        ParsedSource::Local(path) => {
            let resolved = crate::utils::paths::resolve_path(Path::new(&path), environment)
                .map_err(|error| error.to_string())?;
            if !resolved.exists() {
                return Err(format!("Path does not exist: {}", resolved.display()));
            }
        }
        ParsedSource::Npm(_) | ParsedSource::Git(_) => {
            return Ok(not_supported(console, "Installing npm and git packages"));
        }
    }
    manager
        .add_source_to_settings(source, options.local)
        .map_err(|error| error.to_string())?;
    ensure_saved(settings)?;
    console.log(&console.out(Style::Green, &format!("Installed {source}")));
    Ok(0)
}

fn remove(
    console: &Console,
    manager: &DefaultPackageManager,
    settings: &SharedSettings,
    options: &PackageCommandOptions,
) -> Result<i32, String> {
    let source = options.source.as_deref().unwrap_or_default();
    console.log(&console.out(Style::Dim, &format!("Removing {source}...")));
    if !matches!(manager.parse_source(source), ParsedSource::Local(_)) {
        return Ok(not_supported(console, "Removing npm and git packages"));
    }
    let removed = manager
        .remove_source_from_settings(source, options.local)
        .map_err(|error| error.to_string())?;
    ensure_saved(settings)?;
    if !removed {
        return Ok(fail(
            console,
            &format!("No matching package found for {source}"),
        ));
    }
    console.log(&console.out(Style::Green, &format!("Removed {source}")));
    Ok(0)
}

fn list(console: &Console, manager: &DefaultPackageManager) -> Result<i32, String> {
    let configured = manager
        .list_configured_packages()
        .map_err(|error| error.to_string())?;
    if configured.is_empty() {
        console.log(&console.out(Style::Dim, "No packages installed."));
        return Ok(0);
    }
    let print_group = |title: &str, scope: SourceScope| {
        console.log(&console.out(Style::Bold, title));
        for package in configured.iter().filter(|package| package.scope == scope) {
            let display = if package.filtered {
                format!("{} (filtered)", package.source)
            } else {
                package.source.clone()
            };
            console.log(&format!("  {display}"));
            if let Some(path) = &package.installed_path {
                console.log(&console.out(Style::Dim, &format!("    {}", path.display())));
            }
        }
    };
    let has_user = configured
        .iter()
        .any(|package| package.scope == SourceScope::User);
    let has_project = configured
        .iter()
        .any(|package| package.scope == SourceScope::Project);
    if has_user {
        print_group("User packages:", SourceScope::User);
    }
    if has_project {
        if has_user {
            console.log("");
        }
        print_group("Project packages:", SourceScope::Project);
    }
    Ok(0)
}

fn update(
    console: &Console,
    environment: &SessionEnvironment,
    manager: &DefaultPackageManager,
    options: &PackageCommandOptions,
    app: &str,
) -> Result<i32, String> {
    let target = options
        .update_target
        .clone()
        .unwrap_or(UpdateTarget::SelfOnly);
    if options.show_extensions_skipped_note {
        console.log(&console.out(
            Style::Dim,
            &format!("Extensions are skipped. Run {app} update --extensions to update extensions."),
        ));
    }
    if matches!(target, UpdateTarget::All | UpdateTarget::Extensions(_)) {
        let selected = match &target {
            UpdateTarget::Extensions(source) => source.clone(),
            _ => None,
        };
        if let Some(source) = &selected {
            let wanted = manager
                .get_package_identity(source, None)
                .map_err(|error| error.to_string())?;
            let mut matched = false;
            let configured = manager
                .list_configured_packages()
                .map_err(|error| error.to_string())?;
            for package in &configured {
                let identity = manager
                    .get_package_identity(&package.source, Some(package.scope))
                    .map_err(|error| error.to_string())?;
                matched |= identity == wanted;
            }
            if !matched {
                let sources: Vec<String> = configured
                    .into_iter()
                    .map(|package| package.source)
                    .collect();
                return Err(manager.build_no_matching_package_message(source, &sources));
            }
        }
        let remote = match &selected {
            Some(source) => !matches!(manager.parse_source(source), ParsedSource::Local(_)),
            None => manager
                .list_configured_packages()
                .map_err(|error| error.to_string())?
                .iter()
                .any(|package| {
                    !matches!(
                        manager.parse_source(&package.source),
                        ParsedSource::Local(_)
                    )
                }),
        };
        let offline = environment.product_env().offline().is_enabled();
        if remote && !offline {
            return Ok(not_supported(console, "Updating npm and git packages"));
        }
        if offline {
            console.log(&console.out(Style::Yellow, "Skipped package updates (offline mode)"));
        } else {
            let message = match &selected {
                Some(source) => format!("{source} is already up to date"),
                None => "Packages are already up to date".to_owned(),
            };
            console.log(&console.out(Style::Green, &message));
        }
    }
    if matches!(target, UpdateTarget::All | UpdateTarget::SelfOnly) {
        return Ok(fail(
            console,
            &format!(
                "Error: Updating {app} itself is not supported yet. Reinstall {app} to update it."
            ),
        ));
    }
    Ok(0)
}
