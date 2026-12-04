use std::{path::Path, sync::Arc};

use parking_lot::Mutex;
use pixy_ai::auth::{context::EnvContext, types::CredentialStore};
use tokio_util::sync::CancellationToken;

use crate::{
    cli::{
        args::{Args, parse_args},
        auth_check::{
            AuthCheckResult, check_provider_auth, create_auth_check_model_runtime,
            get_provider_credential,
        },
        auth_command::{
            AuthCommand, AuthCommandKind, auth_command_help, get_auth_command_name,
            get_auth_command_usage, is_auth_command_help, parse_auth_command,
            validate_auth_command_args,
        },
        auth_login::{AuthLoginOptions, run_auth_login},
        auth_logout::{AuthLogoutOptions, run_auth_logout},
        auth_terminal::{LoginTerminal, ProcessLoginTerminal},
        credential_print::resolve_credential_for_print,
    },
    core::{
        auth_storage::{AuthStorage, AuthStorageContext, ReadOnlyAuthStorage},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime},
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
    },
    main::console::{Console, Style},
};

fn storage_context(environment: &SessionEnvironment) -> AuthStorageContext {
    let env = environment.clone();
    let auth_context = Arc::new(
        EnvContext::new(
            move |name: &str| env.env(name),
            Some(environment.home_dir().to_owned()),
        )
        .with_working_dir(environment.cwd().to_owned())
        .with_http(
            environment.http_proxy_setting().map(str::to_owned),
            environment.http_idle_timeout_ms(),
        ),
    );
    AuthStorageContext::new(auth_context)
        .with_environment(environment.clone())
        .with_paths(
            Some(environment.home_dir().to_owned()),
            Some(environment.cwd().to_owned()),
        )
}

fn credential_store(
    environment: &SessionEnvironment,
    agent_dir: &Path,
    read_only: bool,
) -> Result<Arc<dyn CredentialStore>, String> {
    let context = storage_context(environment);
    let store: Arc<dyn CredentialStore> = if read_only {
        Arc::new(ReadOnlyAuthStorage::new(agent_dir, context).map_err(|e| e.to_string())?)
    } else {
        Arc::new(AuthStorage::create(agent_dir, context).map_err(|e| e.to_string())?)
    };
    Ok(store)
}

async fn print_runtime(environment: &SessionEnvironment) -> Result<ModelRuntime, String> {
    ModelRuntime::create(
        environment,
        CreateModelRuntimeOptions {
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .map_err(|error| error.to_string())
}

async fn run_check(
    command: &AuthCommand,
    parsed: &Args,
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Result<i32, String> {
    let requested =
        validate_auth_command_args(parsed, AuthCommandKind::Check).map_err(|error| error.0)?;
    let mut credential = None;
    let result = async {
        let store = credential_store(environment, agent_dir, command.no_refresh)?;
        let runtime = create_auth_check_model_runtime(environment, store.clone()).await?;
        let mut result = check_provider_auth(parsed, &runtime, !command.no_refresh)
            .await
            .map_err(|error| error.0)?;
        if command.credentials && result.status == "ready" {
            credential =
                get_provider_credential(&result.provider, &runtime, &store, !command.no_refresh)
                    .await;
            if credential.is_none() {
                result = AuthCheckResult::not_ready(&result.provider, "credential_not_available");
            }
        }
        Ok::<_, String>(result)
    }
    .await
    .unwrap_or_else(|_| {
        AuthCheckResult::invalid(
            requested
                .provider
                .as_deref()
                .or(requested.model.as_deref())
                .unwrap_or_default(),
        )
    });
    let output = if command.json {
        result.to_json(credential.as_deref())
    } else {
        credential
            .clone()
            .unwrap_or_else(|| result.status.to_owned())
    };
    console.log(&output);
    Ok(result.exit_code())
}

fn print_error(console: &Console, message: &str) {
    console.error_line(Style::Red, &format!("Error: {message}"));
}

async fn run_logout(
    args: &[String],
    console: &Console,
    environment: &SessionEnvironment,
    app: &str,
) -> i32 {
    let usage = format!("Usage: {app} auth logout <provider>");
    if args.len() != 1 || args[0].starts_with('-') {
        console.error(&usage);
        return 1;
    }
    let runtime = match print_runtime(environment).await {
        Ok(runtime) => Mutex::new(runtime),
        Err(message) => {
            console.error(&format!("Could not read stored credentials: {message}"));
            return 1;
        }
    };
    run_auth_logout(
        args,
        AuthLogoutOptions {
            runtime: &runtime,
            terminal: console,
            app_name: app,
            signal: CancellationToken::new(),
        },
    )
    .await
}

/// `pixy auth ...`. Returns `None` when `args` is not an auth command.
pub async fn handle_auth_command(
    args: &[String],
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Option<i32> {
    if args.first().is_none_or(|arg| arg != "auth") {
        return None;
    }
    let app = environment.app_config().app_name().to_owned();
    if is_auth_command_help(args) {
        console.log(&auth_command_help());
        return Some(0);
    }
    let without_offline = |rest: &[String]| -> Vec<String> {
        rest.iter()
            .filter(|arg| *arg != "--offline")
            .cloned()
            .collect()
    };
    match args.get(1).map(String::as_str) {
        Some("login") => {
            return Some(
                run_login(
                    &without_offline(&args[2..]),
                    console,
                    environment,
                    agent_dir,
                )
                .await,
            );
        }
        Some("logout") => {
            return Some(
                run_logout(&without_offline(&args[2..]), console, environment, &app).await,
            );
        }
        _ => {}
    }
    let command = match parse_auth_command(args, &app) {
        Ok(Some(command)) => command,
        Ok(None) => return None,
        Err(message) => {
            print_error(console, &message.0);
            return Some(1);
        }
    };
    let parsed = parse_args(&command.args);
    if let Some(option) = parsed.unknown_flags.keys().next() {
        console.error_line(
            Style::Red,
            &format!(
                "Unknown option --{option} for \"{}\".",
                get_auth_command_name(command.kind)
            ),
        );
        console.error_line(
            Style::Dim,
            &format!(
                "Use \"{app} --help\" or \"{}\".",
                get_auth_command_usage(command.kind, &app)
            ),
        );
        return Some(1);
    }
    let failure = if command.kind == AuthCommandKind::Check {
        2
    } else {
        1
    };
    if !parsed.diagnostics.is_empty() {
        let message = parsed
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        print_error(console, &message);
        return Some(failure);
    }
    if command.kind == AuthCommandKind::Check {
        return Some(
            match run_check(&command, &parsed, console, environment, agent_dir).await {
                Ok(code) => code,
                Err(message) => {
                    print_error(console, &message);
                    failure
                }
            },
        );
    }
    let outcome = async {
        let runtime = print_runtime(environment).await?;
        resolve_credential_for_print(&parsed, &runtime, command.kind, command.min_expiry_ms)
            .await
            .map_err(|error| error.0)
    }
    .await;
    Some(match outcome {
        Ok(credential) => {
            console.log(&credential);
            0
        }
        Err(message) => {
            print_error(console, &message);
            failure
        }
    })
}

async fn run_login(
    args: &[String],
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> i32 {
    let signal = CancellationToken::new();
    let runtime_signal = CancellationToken::new();
    let timeout = runtime_signal.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        timeout.cancel();
    });
    let settings = SettingsManager::create(
        environment,
        Some(agent_dir),
        SettingsManagerCreateOptions {
            project_trusted: false,
        },
    );
    let runtime = ModelRuntime::create(
        environment,
        CreateModelRuntimeOptions {
            allow_model_network: false,
            signal: Some(runtime_signal),
            ..Default::default()
        },
    )
    .await;
    timer.abort();
    let (runtime, settings) = match (runtime, settings) {
        (Ok(runtime), Ok(settings)) => (Mutex::new(runtime), Arc::new(Mutex::new(settings))),
        (Err(error), _) => {
            console.error(&format!("Failed to log in: {error}"));
            return 1;
        }
        (_, Err(error)) => {
            console.error(&format!("Failed to log in: {error}"));
            return 1;
        }
    };
    let terminal: Arc<dyn LoginTerminal> = Arc::new(ProcessLoginTerminal::new(
        console.clone(),
        environment.stdin_is_tty() && environment.stdout_is_tty(),
        signal.clone(),
        environment.env_vars(),
    ));
    run_auth_login(
        args,
        AuthLoginOptions {
            runtime: &runtime,
            terminal,
            app_name: environment.app_config().app_name().to_owned(),
            config_dir_name: environment.app_config().config_dir_name().to_owned(),
            agent_dir: agent_dir.to_owned(),
            cwd: environment.cwd().to_owned(),
            device_id: Arc::new(move || settings.lock().get_or_create_device_id()),
            signal,
            offline: environment.product_env().offline().is_present(),
        },
    )
    .await
}
