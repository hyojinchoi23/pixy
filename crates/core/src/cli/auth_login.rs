use std::{path::PathBuf, sync::Arc, time::Duration};

use parking_lot::Mutex;
use pixy_ai::auth::types::{
    AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt, AuthPromptOption,
    AuthType, LoginOptions,
};
use tokio_util::sync::CancellationToken;

use crate::{
    cli::auth_terminal::LoginTerminal,
    core::{
        model_runtime::{
            CatalogRefreshOptions, CredentialOperationError, ModelRuntime, SharedRefreshOptions,
            login_shared, refresh_shared, refresh_shared_catalogs,
        },
        radius::RADIUS_PROVIDER_ID,
        radius_mcp::plan_radius_mcp_server,
    },
    extensions::mcp::config::add_mcp_server_config,
    utils::web_url::{display_url, web_url},
};

const LOGIN_CANCELLED: &str = "Login cancelled";

pub struct AuthLoginOptions<'a> {
    pub runtime: &'a parking_lot::Mutex<ModelRuntime>,
    pub terminal: Arc<dyn LoginTerminal>,
    pub app_name: String,
    pub config_dir_name: String,
    pub agent_dir: PathBuf,
    pub cwd: PathBuf,
    pub device_id: Arc<dyn Fn() -> String + Send + Sync>,
    pub signal: CancellationToken,
    pub offline: bool,
}

struct LoginRequest {
    provider_ref: String,
    api_key: bool,
    browser: bool,
}

fn usage(app: &str) -> String {
    format!("{app} auth login <provider> [--api-key] [--no-browser]")
}

fn parse_request(args: &[String], app: &str) -> Result<LoginRequest, String> {
    let usage_message = format!("Usage: {}", usage(app));
    let mut request = LoginRequest {
        provider_ref: String::new(),
        api_key: false,
        browser: true,
    };
    for arg in args {
        if arg == "--api-key" {
            request.api_key = true;
        } else if arg == "--no-browser" {
            request.browser = false;
        } else if arg.starts_with('-') || !request.provider_ref.is_empty() {
            return Err(usage_message);
        } else {
            request.provider_ref.clone_from(arg);
        }
    }
    if request.provider_ref.is_empty() {
        return Err(usage_message);
    }
    if request.api_key && !request.browser {
        return Err(
            "--no-browser only applies to account sign-in; omit it with --api-key.".to_owned(),
        );
    }
    Ok(request)
}

fn replace_controls(text: &str) -> String {
    pixy_tui::utils::replace_control_characters(text)
}

struct ProviderInfo {
    id: String,
    name: String,
    has_oauth: bool,
    has_api_key_login: bool,
    api_key_name: Option<String>,
}

fn find_providers(runtime: &ModelRuntime, reference: &str) -> Vec<ProviderInfo> {
    let wanted = reference.trim().to_lowercase();
    if wanted.is_empty() {
        return Vec::new();
    }
    runtime
        .get_providers()
        .filter(|provider| {
            provider.id.to_lowercase() == wanted || provider.name.to_lowercase() == wanted
        })
        .map(|provider| ProviderInfo {
            id: provider.id.clone(),
            name: provider.name.clone(),
            has_oauth: provider.auth.oauth.is_some(),
            has_api_key_login: provider
                .auth
                .api_key
                .as_ref()
                .is_some_and(|auth| auth.has_login()),
            api_key_name: provider
                .auth
                .api_key
                .as_ref()
                .map(|auth| auth.name().to_owned()),
        })
        .collect()
}

fn select_auth_type(provider: &ProviderInfo, api_key: bool, app: &str) -> Result<AuthType, String> {
    if !api_key && provider.has_oauth {
        return Ok(AuthType::OAuth);
    }
    if provider.has_api_key_login {
        return Ok(AuthType::ApiKey);
    }
    if api_key && provider.has_oauth {
        return Err(format!(
            "{} has no API key login. Omit --api-key to sign in.",
            provider.name
        ));
    }
    let method = provider
        .api_key_name
        .clone()
        .unwrap_or_else(|| "ambient credentials".to_owned());
    Err(format!(
        "{} is configured outside {app} ({method}).",
        provider.name
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MethodChoice {
    Ask,
    Browser,
    Other,
}

struct LoginInteraction {
    signal: CancellationToken,
    provider_id: String,
    app: String,
    browser: bool,
    choice: MethodChoice,
    terminal: Arc<dyn LoginTerminal>,
    skipped: Mutex<Vec<String>>,
}

fn terminal_error(message: String) -> AuthError {
    if message == LOGIN_CANCELLED {
        AuthError::new(AuthErrorKind::Cancelled, LOGIN_CANCELLED)
    } else {
        AuthError::new(AuthErrorKind::Auth, message)
    }
}

impl LoginInteraction {
    async fn select_in_terminal(
        &self,
        message: &str,
        options: &[AuthPromptOption],
        signal: &CancellationToken,
    ) -> Result<String, AuthError> {
        self.terminal.write(message);
        for (index, option) in options.iter().enumerate() {
            let description = option
                .description
                .as_ref()
                .map(|text| format!(" - {text}"))
                .unwrap_or_default();
            self.terminal
                .write(&format!("  {}. {}{description}", index + 1, option.label));
        }
        loop {
            let answer = self
                .terminal
                .question(&format!("Select 1-{}: ", options.len()), signal)
                .await
                .map_err(terminal_error)?;
            let chosen = answer
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|number| *number >= 1)
                .and_then(|number| options.get(number - 1));
            if let Some(option) = chosen {
                return Ok(option.id.clone());
            }
            self.terminal
                .write(&format!("Enter a number from 1 to {}.", options.len()));
        }
    }

    async fn select_method(
        &self,
        message: &str,
        options: &[AuthPromptOption],
        signal: &CancellationToken,
    ) -> Result<String, AuthError> {
        let Some((first, others)) = options.split_first() else {
            return self.select_in_terminal(message, options, signal).await;
        };
        match self.choice {
            MethodChoice::Ask => self.select_in_terminal(message, options, signal).await,
            MethodChoice::Browser => {
                *self.skipped.lock() = others.iter().map(|option| option.label.clone()).collect();
                Ok(first.id.clone())
            }
            MethodChoice::Other => {
                let Some((only, more)) = others.split_first() else {
                    return Ok(first.id.clone());
                };
                if !more.is_empty() {
                    return self.select_in_terminal(message, others, signal).await;
                }
                self.terminal.write(&format!("{message} {}", only.label));
                Ok(only.id.clone())
            }
        }
    }

    async fn answer(
        &self,
        prompt: AuthPrompt,
        signal: &CancellationToken,
    ) -> Result<String, AuthError> {
        let field = |message: &str, placeholder: &str| {
            if placeholder.is_empty() {
                format!("{message}: ")
            } else {
                format!("{message} ({placeholder}): ")
            }
        };
        match prompt {
            AuthPrompt::Select { message, options } => {
                self.select_method(&message, &options, signal).await
            }
            AuthPrompt::Secret {
                message,
                placeholder,
            } => self
                .terminal
                .secret(&field(&message, &placeholder.unwrap_or_default()), signal)
                .await
                .map_err(terminal_error),
            AuthPrompt::Text {
                message,
                placeholder,
            } => self
                .terminal
                .question(&field(&message, &placeholder.unwrap_or_default()), signal)
                .await
                .map_err(terminal_error),
            AuthPrompt::ManualCode {
                message,
                placeholder,
            } => self
                .terminal
                .question(&field(&message, &placeholder), signal)
                .await
                .map_err(terminal_error),
        }
    }
}

impl AuthInteraction for LoginInteraction {
    fn prompt(
        &self,
        prompt: AuthPrompt,
        prompt_signal: CancellationToken,
    ) -> AuthFuture<'_, String> {
        Box::pin(async move {
            let signal = CancellationToken::new();
            let watcher = {
                let signal = signal.clone();
                let outer = self.signal.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        () = outer.cancelled() => {}
                        () = prompt_signal.cancelled() => {}
                    }
                    signal.cancel();
                })
            };
            let answer = self.answer(prompt, &signal).await;
            watcher.abort();
            answer
        })
    }

    fn notify(&self, event: AuthEvent) {
        match event {
            AuthEvent::AuthUrl { url, instructions } => {
                self.terminal.write(&format!(
                    "Open this URL to sign in:\n  {}",
                    display_url(&url)
                ));
                if let Some(instructions) = instructions {
                    self.terminal.write(&instructions);
                }
                if let Some(target) = web_url(&url)
                    && self.browser
                {
                    self.terminal.open_url(&target);
                }
                let rerun = format!(
                    "\"{} auth login {} --no-browser\"",
                    self.app, self.provider_id
                );
                let skipped = self.skipped.lock().clone();
                match skipped.as_slice() {
                    [] => {}
                    [only] => self
                        .terminal
                        .write(&format!("To use \"{only}\" instead, run {rerun}")),
                    many => {
                        let labels = many
                            .iter()
                            .map(|label| format!("\"{label}\""))
                            .collect::<Vec<_>>()
                            .join(", ");
                        self.terminal.write(&format!(
                            "Other sign-in methods: {labels}. Run {rerun} to choose one."
                        ));
                    }
                }
            }
            AuthEvent::DeviceCode {
                user_code,
                verification_uri,
                open_browser_on_confirm,
                ..
            } => {
                self.terminal.write(&format!(
                    "Open {} and enter code: {user_code}",
                    display_url(&verification_uri)
                ));
                if let Some(target) = web_url(&verification_uri)
                    && self.browser
                    && open_browser_on_confirm != Some(false)
                {
                    self.terminal.open_url(&target);
                }
                self.terminal.write("Waiting for authentication...");
            }
            AuthEvent::Info { message, links } => {
                self.terminal.write(&message);
                for link in links {
                    let label = link
                        .label
                        .map(|label| format!("{label}: "))
                        .unwrap_or_default();
                    self.terminal
                        .write(&format!("  {label}{}", display_url(&link.url)));
                }
            }
            AuthEvent::Progress { message } => self.terminal.write(&message),
        }
    }
}

fn configure_radius_mcp_server(
    provider_name: &str,
    provider_id: &str,
    options: &AuthLoginOptions<'_>,
) {
    let Some(plan) = plan_radius_mcp_server(
        provider_id,
        &options.agent_dir,
        &options.cwd,
        &options.config_dir_name,
        &options.runtime.lock().radius_gateway(provider_id),
    ) else {
        return;
    };
    match add_mcp_server_config(&plan.path, &plan.name, &plan.config) {
        Ok(replaced) => options.terminal.write(&format!(
            "{} MCP server \"{}\" in {} to use the {provider_name} login.",
            if replaced { "Updated" } else { "Added" },
            plan.name,
            plan.path.display()
        )),
        Err(message) => options.terminal.error(&format!(
            "Could not update {}: {message}",
            plan.path.display()
        )),
    }
}

async fn refresh_provider_catalog(
    provider_name: &str,
    provider_id: &str,
    options: &mut AuthLoginOptions<'_>,
) {
    let app = options.app_name.clone();
    let terminal = options.terminal.clone();
    let outer = options.signal.clone();
    if options.offline {
        return;
    }
    let timeout = CancellationToken::new();
    let timeout_handle = timeout.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        timeout_handle.cancel();
    });
    let combined = CancellationToken::new();
    let watcher = {
        let combined = combined.clone();
        let outer = outer.clone();
        let timeout = timeout.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = outer.cancelled() => {}
                () = timeout.cancelled() => {}
            }
            combined.cancel();
        })
    };
    let catalogs = refresh_shared_catalogs(
        options.runtime,
        CatalogRefreshOptions {
            signal: combined.clone(),
            providers: Some(vec![provider_id.to_owned()]),
            ..Default::default()
        },
    )
    .await;
    let models = refresh_shared(
        options.runtime,
        SharedRefreshOptions {
            providers: Some(vec![provider_id.to_owned()]),
            allow_network: true,
            signal: combined.clone(),
            ..Default::default()
        },
    )
    .await;
    timer.abort();
    watcher.abort();
    let aborted = catalogs.aborted || models.aborted || combined.is_cancelled();
    let failed = !catalogs.errors.is_empty() || !models.errors.is_empty();
    if outer.is_cancelled() {
        terminal.write(&format!(
            "Skipped the {provider_name} model catalog refresh; {app} refreshes it on next start."
        ));
    } else if aborted {
        terminal.write(&format!(
            "The {provider_name} model catalog refresh timed out; {app} refreshes it on next start."
        ));
    } else if failed {
        terminal.write(&format!(
            "The {provider_name} model catalog could not be refreshed; {app} retries on next start."
        ));
    }
}

/// `auth login <provider>`: signs in from the terminal and returns the exit code. Ctrl+C
/// (SIGINT, or the console's Ctrl+C event) cancels the login.
pub async fn run_auth_login(args: &[String], options: AuthLoginOptions<'_>) -> i32 {
    let signal = options.signal.clone();
    let interrupt = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    tokio::task::yield_now().await;
    let code = login_flow(args, options).await;
    interrupt.abort();
    code
}

async fn login_flow(args: &[String], mut options: AuthLoginOptions<'_>) -> i32 {
    let terminal = options.terminal.clone();
    let app = options.app_name.clone();
    let request = match parse_request(args, &app) {
        Ok(request) => request,
        Err(message) => {
            terminal.error(&message);
            return 1;
        }
    };
    let Some(provider) = find_providers(&options.runtime.lock(), &request.provider_ref)
        .into_iter()
        .next()
    else {
        let mut ids: Vec<String> = options
            .runtime
            .lock()
            .get_providers()
            .filter(|candidate| {
                candidate.auth.oauth.is_some()
                    || candidate
                        .auth
                        .api_key
                        .as_ref()
                        .is_some_and(|auth| auth.has_login())
            })
            .map(|candidate| candidate.id.clone())
            .collect();
        ids.sort();
        terminal.error(&format!(
            "Unknown provider \"{}\".",
            replace_controls(&request.provider_ref)
        ));
        terminal.error(&format!("Providers: {}", ids.join(", ")));
        return 1;
    };
    if !terminal.interactive() {
        terminal.error(&format!(
            "\"{}\" requires an interactive terminal",
            usage(&app)
        ));
        return 1;
    }
    let auth_type = match select_auth_type(&provider, request.api_key, &app) {
        Ok(auth_type) => auth_type,
        Err(message) => {
            terminal.error(&message);
            return 1;
        }
    };
    let interaction = LoginInteraction {
        signal: options.signal.clone(),
        provider_id: provider.id.clone(),
        app: app.clone(),
        browser: request.browser,
        choice: if auth_type == AuthType::ApiKey {
            MethodChoice::Ask
        } else if request.browser {
            MethodChoice::Browser
        } else {
            MethodChoice::Other
        },
        terminal: terminal.clone(),
        skipped: Mutex::default(),
    };
    let device_id = options.device_id.clone();
    let signal = options.signal.clone();
    let login = login_shared(
        options.runtime,
        &provider.id,
        auth_type,
        &interaction,
        LoginOptions {
            get_device_id: Some(&*device_id),
            agent_name: None,
        },
        &signal,
    )
    .await;
    match login {
        Ok(_) => {}
        Err(CredentialOperationError::Synchronization(error)) => {
            terminal.error(&format!(
                "Logged in to {}, but local model state could not be synchronized: {error}",
                provider.name
            ));
            return 1;
        }
        Err(CredentialOperationError::Auth(error)) => {
            if signal.is_cancelled()
                || error.kind == AuthErrorKind::Cancelled
                || error.message == LOGIN_CANCELLED
            {
                terminal.error("Login cancelled.");
            } else {
                terminal.error(&format!(
                    "Failed to log in to {}: {}",
                    provider.name, error.message
                ));
            }
            return 1;
        }
    }
    terminal.write(&format!(
        "{}. Credentials saved to {}",
        if auth_type == AuthType::OAuth {
            format!("Logged in to {}", provider.name)
        } else {
            format!("Saved API key for {}", provider.name)
        },
        options.agent_dir.join("auth.json").display()
    ));
    refresh_provider_catalog(&provider.name, &provider.id, &mut options).await;
    if provider.id == RADIUS_PROVIDER_ID {
        configure_radius_mcp_server(&provider.name, &provider.id, &options);
    }
    0
}
