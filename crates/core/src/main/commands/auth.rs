use std::{path::Path, sync::Arc};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_ai::{
    auth::{
        context::EnvContext,
        resolve::AuthResolutionOverrides,
        types::{
            AuthOperationOptions, AuthResult, AuthType, Credential, CredentialInfo, CredentialStore,
        },
    },
    types::Model,
};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    cli::args::{Args, parse_args},
    core::{
        auth_storage::{AuthStorage, AuthStorageContext, ReadOnlyAuthStorage},
        model_resolver::{
            ModelReferenceRequest, ModelReferenceResult, ResolveCliModelOptions, ThinkingSuffix,
            resolve_cli_model, resolve_model_reference,
        },
        model_runtime::{
            CreateModelRuntimeOptions, CredentialOperationError, ModelRuntime, logout_shared,
        },
        models_store::InMemoryCodingAgentModelsStore,
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
    },
    main::{
        commands::auth_login::{AuthLoginOptions, LoginTerminal, run_auth_login},
        console::{Console, Style},
    },
    utils::{
        console_echo::EchoGuard, open_browser::open_browser_with_env, platform::HostPlatform,
        terminal_input::TerminalInput, terminal_question::TerminalQuestionError, text::trim_js,
    },
};

const DEFAULT_BEARER_TOKEN_MIN_EXPIRY_MS: u64 = 30 * 60_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Check,
    ApiKey,
    BearerToken,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Check => "auth check",
            Self::ApiKey => "auth print-api-key",
            Self::BearerToken => "auth print-bearer-token",
        }
    }

    fn usage(self, app: &str) -> String {
        match self {
            Self::Check => format!(
                "{app} auth check --provider <provider> [--json] [--credentials] [--no-refresh]"
            ),
            Self::ApiKey => {
                format!("{app} auth print-api-key --provider <provider> [--model <model>]")
            }
            Self::BearerToken => format!(
                "{app} auth print-bearer-token --provider <provider> [--model <model>] [--min-expiry <duration>]"
            ),
        }
    }
}

struct Command {
    kind: Kind,
    args: Vec<String>,
    json: bool,
    credentials: bool,
    no_refresh: bool,
    min_expiry_ms: Option<u64>,
}

fn is_help(args: &[String]) -> bool {
    args.first().is_some_and(|arg| arg == "auth")
        && (args.get(1).is_none_or(|arg| arg == "help")
            || args.iter().any(|arg| arg == "--help" || arg == "-h"))
}

const HELP: &str = "Usage:
  pi auth login <provider> [--api-key] [--no-browser]
  pi auth logout <provider>
  pi auth print-api-key [--provider <provider>] [--model <model>]
  pi auth print-bearer-token [--provider <provider>] [--model <model>] [--min-expiry <duration>]
  pi auth check [--provider <provider>] [--model <model>] [--json] [--credentials] [--no-refresh]

Log in to and out of model providers, print their credentials for external clients, or check that they are ready.
Credentials are stored in ~/.pi/agent/auth.json.

Commands:
  login <provider>        Sign in with an account in the browser, or save an API key, then exit
  logout <provider>       Remove the stored credentials; environment variables and models.json stay
  print-api-key           Print the resolved API key
  print-bearer-token      Print a resolved OAuth bearer token (refreshes if expired)
  check                   Print ready, not_ready, or invalid; exit with 0, 1, or 2

Options for print-api-key, print-bearer-token, and check (at least one is required):
  --provider <provider>   Resolve credentials for a provider
  --model <model>         Resolve credentials from a model

Options for login:
  --api-key               Save an API key instead of signing in with an account
  --no-browser            Do not open a browser; use another sign-in method, e.g. device code

Other options:
  --min-expiry <duration> Minimum remaining token lifetime for print-bearer-token, e.g. 30m or 1h
  --json                  Print the check result as JSON
  --credentials           Emit the credential from check, or include it in JSON output
  --no-refresh            Do not refresh expired OAuth credentials during check";

fn parse_duration_ms(value: &str) -> Option<u64> {
    let split = value.find(|ch: char| !ch.is_ascii_digit())?;
    let (digits, unit) = value.split_at(split);
    if digits.is_empty() {
        return None;
    }
    let amount: u64 = digits.parse().ok()?;
    let factor = match unit.to_ascii_lowercase().as_str() {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    Some(amount * factor)
}

fn parse_command(args: &[String], app: &str) -> Result<Option<Command>, String> {
    if args.first().is_none_or(|arg| arg != "auth") {
        return Ok(None);
    }
    let kind = match args.get(1).map(String::as_str) {
        Some("check") => Kind::Check,
        Some("print-api-key") => Kind::ApiKey,
        Some("print-bearer-token") => Kind::BearerToken,
        other => {
            return Err(format!(
                "Unknown auth command \"{}\". Use \"{app} auth login\", \"{app} auth logout\", \"{app} auth print-api-key\", \"{app} auth print-bearer-token\", or \"{app} auth check\".",
                other.unwrap_or_default()
            ));
        }
    };
    let mut command = Command {
        kind,
        args: Vec::new(),
        json: false,
        credentials: false,
        no_refresh: false,
        min_expiry_ms: None,
    };
    let mut index = 2;
    while index < args.len() {
        let arg = args[index].as_str();
        index += 1;
        match arg {
            "--min-expiry" => {
                if kind != Kind::BearerToken {
                    return Err("--min-expiry is only supported by print-bearer-token".into());
                }
                let value = args.get(index);
                index += 1;
                command.min_expiry_ms = Some(
                    value
                        .and_then(|value| parse_duration_ms(value))
                        .ok_or("--min-expiry must use a duration such as 30m or 1h")?,
                );
            }
            "--json" | "--credentials" | "--no-refresh" => {
                if kind != Kind::Check {
                    return Err(format!("{arg} is only supported by auth check"));
                }
                match arg {
                    "--json" => command.json = true,
                    "--credentials" => command.credentials = true,
                    _ => command.no_refresh = true,
                }
            }
            _ => command.args.push(arg.to_owned()),
        }
    }
    Ok(Some(command))
}

struct Requested {
    provider: Option<String>,
    model: Option<String>,
}

fn validate(parsed: &Args, kind: Kind) -> Result<Requested, String> {
    let clean = |value: &Option<String>| {
        value
            .as_deref()
            .map(trim_js)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let provider = clean(&parsed.provider);
    let model = clean(&parsed.model);
    if let Some(option) = parsed.unknown_flags.keys().next() {
        return Err(format!(
            "Unknown option --{option} for \"{}\".",
            kind.name()
        ));
    }
    if parsed.api_key.is_some() || !parsed.messages.is_empty() || !parsed.file_args.is_empty() {
        return Err("Auth commands only accept --provider and --model".into());
    }
    if provider.is_none() && model.is_none() {
        return Err(if kind == Kind::Check {
            "Auth checks require --provider <provider> or --model <model>"
        } else {
            "Credential printing requires --provider <provider> or --model <model>"
        }
        .into());
    }
    Ok(Requested { provider, model })
}

fn credential_of(auth: Option<&AuthResult>) -> Option<String> {
    let auth = auth?;
    if let Some(key) = auth.auth.api_key.as_ref().filter(|key| !key.is_empty()) {
        return Some(key.clone());
    }
    let (_, value) = auth
        .auth
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))?;
    let value = value.as_deref()?;
    let (scheme, token) = value.split_once(|ch: char| ch.is_whitespace())?;
    (scheme.eq_ignore_ascii_case("bearer") && !trim_js(token).is_empty())
        .then(|| trim_js(token).to_owned())
}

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

fn resolve_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

async fn resolve_credential_for_print(
    parsed: &Args,
    runtime: &ModelRuntime,
    kind: Kind,
    min_expiry_ms: Option<u64>,
) -> Result<String, String> {
    let requested = validate(parsed, kind)?;
    let credential_types: Vec<CredentialInfo> = runtime
        .list_credentials(AuthOperationOptions::default())
        .await
        .map_err(resolve_error)?;
    let type_of = |id: &str| {
        credential_types
            .iter()
            .find(|info| info.provider_id == id)
            .map(|info| info.auth_type)
    };
    let mut providers: Vec<(String, Option<Arc<Model>>)> = Vec::new();
    if let Some(cli_provider) = &requested.provider {
        let provider = runtime.get_provider(cli_provider).ok_or_else(|| {
            format!(
                "Unknown provider \"{cli_provider}\". Use --list-models to see available providers."
            )
        })?;
        match &requested.model {
            Some(cli_model) => {
                let resolved = resolve_cli_model(
                    runtime,
                    ResolveCliModelOptions {
                        cli_provider: Some(&provider.id),
                        cli_model: Some(cli_model),
                        ..Default::default()
                    },
                )
                .map_err(resolve_error)?
                .ok_or("Unable to resolve the requested provider/model")?;
                providers.push((provider.id.clone(), Some(resolved.model.model.clone())));
            }
            None => providers.push((provider.id.clone(), None)),
        }
    } else {
        let cli_model = requested.model.clone().unwrap_or_default();
        let models = runtime.get_models(None);
        for provider in runtime.get_providers() {
            if type_of(&provider.id).is_none() {
                continue;
            }
            let resolved = resolve_model_reference(
                ModelReferenceRequest {
                    text: &cli_model,
                    provider: Some(&provider.id),
                    thinking_suffix: ThinkingSuffix::Strict,
                    fuzzy: true,
                },
                &models,
                |_| true,
            );
            if let ModelReferenceResult::Resolved { model, .. } = resolved {
                providers.push((provider.id.clone(), Some(model.model.clone())));
            }
        }
        if providers.is_empty() {
            return Err(format!(
                "Model \"{cli_model}\" not found. Use --list-models to see available models."
            ));
        }
    }
    let mut credentials: Vec<(String, String)> = Vec::new();
    for (id, model) in &providers {
        let kind_type = type_of(id);
        if kind == Kind::ApiKey && kind_type == Some(AuthType::OAuth) {
            continue;
        }
        if kind == Kind::BearerToken && kind_type != Some(AuthType::OAuth) {
            continue;
        }
        let overrides = AuthResolutionOverrides {
            min_oauth_validity_ms: (kind == Kind::BearerToken)
                .then_some(min_expiry_ms.unwrap_or(DEFAULT_BEARER_TOKEN_MIN_EXPIRY_MS)),
            ..Default::default()
        };
        let auth = match model {
            Some(model) => runtime.get_model_auth(model, overrides).await,
            None => runtime.get_auth(id, overrides).await,
        }
        .map_err(resolve_error)?;
        if let Some(value) = credential_of(auth.as_ref()) {
            credentials.push((id.clone(), value));
        }
    }
    if credentials.len() == 1 {
        return Ok(credentials.remove(0).1);
    }
    if credentials.is_empty() {
        let first = providers.first().map(|(id, _)| id.as_str());
        let kind_type = first.and_then(type_of);
        if requested.provider.is_some() {
            if kind == Kind::ApiKey && kind_type == Some(AuthType::OAuth) {
                return Err(format!(
                    "Provider \"{}\" is configured with OAuth, not an API key",
                    first.unwrap_or_default()
                ));
            }
            if kind == Kind::BearerToken && kind_type != Some(AuthType::OAuth) {
                return Err(format!(
                    "Provider \"{}\" is not configured with an OAuth bearer token",
                    first.unwrap_or_default()
                ));
            }
        }
        return Err(format!(
            "No usable {} is configured",
            if kind == Kind::ApiKey {
                "API key"
            } else {
                "OAuth bearer token"
            }
        ));
    }
    Err(format!(
        "Multiple configured providers matched ({}). Specify --provider.",
        credentials
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

struct CheckResult {
    status: &'static str,
    provider: String,
    reason: Option<&'static str>,
    auth_type: Option<&'static str>,
}

impl CheckResult {
    fn exit_code(&self) -> i32 {
        match self.status {
            "ready" => 0,
            "not_ready" => 1,
            _ => 2,
        }
    }

    fn to_json(&self, credential: Option<&str>) -> String {
        let mut map = Map::new();
        map.insert("status".into(), Value::String(self.status.into()));
        map.insert("provider".into(), Value::String(self.provider.clone()));
        if let Some(reason) = self.reason {
            map.insert("reason".into(), Value::String(reason.into()));
        }
        if let Some(auth_type) = self.auth_type {
            map.insert("authType".into(), Value::String(auth_type.into()));
        }
        if let Some(credential) = credential {
            map.insert("credentials".into(), Value::String(credential.into()));
        }
        Value::Object(map).to_string()
    }
}

fn not_ready(provider: &str, reason: &'static str) -> CheckResult {
    CheckResult {
        status: "not_ready",
        provider: provider.to_owned(),
        reason: Some(reason),
        auth_type: None,
    }
}

fn invalid(provider: &str) -> CheckResult {
    CheckResult {
        status: "invalid",
        provider: provider.to_owned(),
        reason: Some("invalid_state"),
        auth_type: None,
    }
}

async fn check_provider_auth(
    requested: &Requested,
    runtime: &ModelRuntime,
    refresh: bool,
) -> Result<CheckResult, String> {
    let mut provider = requested.provider.clone();
    if let Some(cli_model) = &requested.model {
        let resolved = resolve_cli_model(
            runtime,
            ResolveCliModelOptions {
                cli_provider: requested.provider.as_deref(),
                cli_model: Some(cli_model),
                ..Default::default()
            },
        )
        .map_err(resolve_error)?
        .ok_or_else(|| format!("Unable to resolve model \"{cli_model}\""))?;
        provider = Some(resolved.model.provider.clone());
    }
    let provider = provider.ok_or("Unable to resolve an auth provider")?;
    if runtime.get_error().is_some() {
        return Ok(invalid(&provider));
    }
    if runtime.get_provider(&provider).is_none() {
        return Ok(not_ready(&provider, "provider_not_found"));
    }
    let Ok(check) = runtime
        .check_auth(&provider, AuthOperationOptions::default())
        .await
    else {
        return Ok(invalid(&provider));
    };
    let Some(check) = check else {
        return Ok(not_ready(&provider, "credentials_not_configured"));
    };
    if refresh {
        match runtime.get_auth(&provider, Default::default()).await {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(not_ready(&provider, "credentials_not_configured")),
            Err(_) => return Ok(invalid(&provider)),
        }
    }
    Ok(CheckResult {
        status: "ready",
        provider,
        reason: None,
        auth_type: Some(match check.auth_type {
            AuthType::ApiKey => "api_key",
            AuthType::OAuth => "oauth",
        }),
    })
}

async fn provider_credential(
    provider: &str,
    runtime: &ModelRuntime,
    store: &Arc<dyn CredentialStore>,
    refresh: bool,
) -> Option<String> {
    let credential = store
        .read(provider, AuthOperationOptions::default())
        .await
        .ok()
        .flatten();
    if !refresh && let Some(Credential::OAuth(oauth)) = &credential {
        return Some(oauth.access.clone());
    }
    let auth = runtime.get_auth(provider, Default::default()).await.ok()?;
    credential_of(auth.as_ref())
}

async fn run_check(
    command: &Command,
    parsed: &Args,
    console: &Console,
    environment: &SessionEnvironment,
    agent_dir: &Path,
) -> Result<i32, String> {
    let requested = validate(parsed, Kind::Check)?;
    let mut credential = None;
    let result = async {
        let store = credential_store(environment, agent_dir, command.no_refresh)?;
        let runtime = ModelRuntime::create(
            environment,
            CreateModelRuntimeOptions {
                credentials: Some(store.clone()),
                models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
                allow_model_network: false,
                skip_initial_refresh: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|error| error.to_string())?;
        let mut result = check_provider_auth(&requested, &runtime, !command.no_refresh).await?;
        if command.credentials && result.status == "ready" {
            credential =
                provider_credential(&result.provider, &runtime, &store, !command.no_refresh).await;
            if credential.is_none() {
                result = not_ready(&result.provider, "credential_not_available");
            }
        }
        Ok::<_, String>(result)
    }
    .await
    .unwrap_or_else(|_| {
        invalid(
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
    let [provider_ref] = args else {
        console.error(&usage);
        return 1;
    };
    if provider_ref.starts_with('-') {
        console.error(&usage);
        return 1;
    }
    let runtime = match print_runtime(environment).await {
        Ok(runtime) => runtime,
        Err(message) => {
            console.error(&format!("Could not read stored credentials: {message}"));
            return 1;
        }
    };
    let stored = match runtime
        .list_credentials(AuthOperationOptions::default())
        .await
    {
        Ok(stored) => stored,
        Err(error) => {
            console.error(&format!("Could not read stored credentials: {error}"));
            return 1;
        }
    };
    let wanted = trim_js(provider_ref).to_lowercase();
    let provider = (!wanted.is_empty())
        .then(|| {
            runtime.get_providers().find(|provider| {
                provider.id.to_lowercase() == wanted || provider.name.to_lowercase() == wanted
            })
        })
        .flatten()
        .map(|provider| (provider.id.clone(), provider.name.clone()));
    let id = provider
        .as_ref()
        .map_or(provider_ref.as_str(), |(id, _)| id.as_str());
    let credential = stored.iter().find(|info| info.provider_id == id);
    if provider.is_none() && credential.is_none() {
        console.error(&format!("Unknown provider \"{provider_ref}\"."));
        let mut ids: Vec<&str> = stored
            .iter()
            .map(|info| info.provider_id.as_str())
            .collect();
        ids.sort_unstable();
        console.error(&format!(
            "Stored credentials: {}",
            if ids.is_empty() {
                "none".to_owned()
            } else {
                ids.join(", ")
            }
        ));
        return 1;
    }
    let name = provider
        .as_ref()
        .map_or(provider_ref.as_str(), |(_, name)| name.as_str())
        .to_owned();
    let Some(credential) = credential else {
        console.log(&format!(
            "No stored credentials for {name}. Environment variables and models.json config are unchanged."
        ));
        return 0;
    };
    let auth_type = credential.auth_type;
    let runtime = Mutex::new(runtime);
    if let Err(error) = logout_shared(&runtime, id, &CancellationToken::new()).await {
        console.error(&logout_failure_message(&name, &error));
        return 1;
    }
    console.log(&if auth_type == AuthType::OAuth {
        format!("Logged out of {name}.")
    } else {
        format!(
            "Removed stored API key for {name}. Environment variables and models.json config are unchanged."
        )
    });
    0
}

pub fn logout_failure_message(provider_name: &str, error: &CredentialOperationError) -> String {
    match error {
        CredentialOperationError::Synchronization(error) => format!(
            "Credentials removed for {provider_name}, but local model state could not be synchronized: {error}"
        ),
        CredentialOperationError::Auth(error) => format!("Logout failed: {}", error.message),
    }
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
    if is_help(args) {
        console.log(HELP);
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
    let command = match parse_command(args, &app) {
        Ok(Some(command)) => command,
        Ok(None) => return None,
        Err(message) => {
            print_error(console, &message);
            return Some(1);
        }
    };
    let parsed = parse_args(&command.args);
    if let Some(option) = parsed.unknown_flags.keys().next() {
        console.error_line(
            Style::Red,
            &format!("Unknown option --{option} for \"{}\".", command.kind.name()),
        );
        console.error_line(
            Style::Dim,
            &format!("Use \"{app} --help\" or \"{}\".", command.kind.usage(&app)),
        );
        return Some(1);
    }
    let failure = if command.kind == Kind::Check { 2 } else { 1 };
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
    if command.kind == Kind::Check {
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
        resolve_credential_for_print(&parsed, &runtime, command.kind, command.min_expiry_ms).await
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

pub struct ProcessLoginTerminal {
    console: Console,
    interactive: bool,
    interrupt: CancellationToken,
    env: Vec<(String, String)>,
    input: tokio::sync::Mutex<Option<TerminalInput>>,
}

impl ProcessLoginTerminal {
    pub fn new(
        console: Console,
        interactive: bool,
        interrupt: CancellationToken,
        env: Vec<(String, String)>,
    ) -> Self {
        Self {
            console,
            interactive,
            interrupt,
            env,
            input: tokio::sync::Mutex::new(None),
        }
    }

    pub fn with_input(mut self, input: TerminalInput) -> Self {
        self.input = tokio::sync::Mutex::new(Some(input));
        self
    }

    async fn read_line(&self, message: &str, signal: &CancellationToken) -> Result<String, String> {
        let _ = self.console.write_stdout_raw(message);
        let mut slot = self.input.lock().await;
        if slot.is_none() {
            match TerminalInput::standard() {
                Ok(input) => *slot = Some(input),
                Err(error) => {
                    return Err(match error.kind() {
                        std::io::ErrorKind::UnexpectedEof => {
                            self.interrupt.cancel();
                            "Login cancelled".to_owned()
                        }
                        _ => error.to_string(),
                    });
                }
            }
        }
        let line = match slot.as_mut() {
            Some(input) => input.read_line(signal).await,
            None => Err(TerminalQuestionError::Io(
                std::io::ErrorKind::UnexpectedEof.into(),
            )),
        };
        line.map_err(|error| match error {
            TerminalQuestionError::Aborted => {
                self.interrupt.cancel();
                "Login cancelled".to_owned()
            }
            TerminalQuestionError::Io(error)
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                self.interrupt.cancel();
                "Login cancelled".to_owned()
            }
            TerminalQuestionError::Io(error) => error.to_string(),
        })
    }
}

impl LoginTerminal for ProcessLoginTerminal {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn write(&self, line: &str) {
        self.console.log(line);
    }

    fn error(&self, line: &str) {
        self.console.error(line);
    }

    fn question<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(self.read_line(message, signal))
    }

    fn secret<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let echo = EchoGuard::disable()?;
            let answer = self.read_line(message, signal).await;
            drop(echo);
            let _ = self.console.write_stdout_raw("\n");
            answer
        })
    }

    fn open_url(&self, url: &str) {
        open_browser_with_env(HostPlatform::current(), url, &self.env);
    }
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
            offline: environment.env("PI_OFFLINE").is_some(),
        },
    )
    .await
}
