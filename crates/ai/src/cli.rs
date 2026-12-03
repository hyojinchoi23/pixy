use std::{
    collections::HashMap,
    io::{BufRead, Write},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    auth::context::EnvContext,
    auth::types::{
        AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        LoginOptions,
    },
    models::Provider,
};

pub const AUTH_FILE: &str = "auth.json";

pub struct EnvironmentSnapshot {
    pub env: HashMap<String, String>,
    pub cwd: PathBuf,
}

pub fn environment_context(snapshot: EnvironmentSnapshot) -> Arc<dyn AuthContext> {
    let EnvironmentSnapshot { env, cwd } = snapshot;
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    Arc::new(EnvContext::new(move |name: &str| env.get(name).cloned(), home).with_working_dir(cwd))
}

pub struct CliContext {
    pub providers: Vec<Arc<dyn Provider>>,
    pub input: Box<dyn BufRead + Send>,
    pub output: Box<dyn Write + Send>,
    pub auth_file: PathBuf,
}

struct Terminal {
    input: Mutex<Box<dyn BufRead + Send>>,
    output: Mutex<Box<dyn Write + Send>>,
}

impl Terminal {
    fn print(&self, text: &str) {
        let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(output, "{text}");
        let _ = output.flush();
    }

    fn ask(&self, question: &str) -> String {
        {
            let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = write!(output, "{question}");
            let _ = output.flush();
        }
        let mut line = String::new();
        let mut input = self.input.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = input.read_line(&mut line);
        line.trim_end_matches(['\n', '\r']).to_owned()
    }
}

struct CliInteraction(Arc<Terminal>);

impl AuthInteraction for CliInteraction {
    fn prompt(&self, prompt: AuthPrompt, _signal: CancellationToken) -> AuthFuture<'_, String> {
        let terminal = self.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || answer_prompt(&terminal, prompt))
                .await
                .map_err(|error| AuthError::new(AuthErrorKind::Io, error.to_string()))?
        })
    }

    fn notify(&self, event: AuthEvent) {
        match event {
            AuthEvent::AuthUrl { url, instructions } => {
                self.0
                    .print(&format!("\nOpen this URL in your browser:\n{url}"));
                if let Some(instructions) = instructions.filter(|text| !text.is_empty()) {
                    self.0.print(&instructions);
                }
            }
            AuthEvent::DeviceCode {
                user_code,
                verification_uri,
                ..
            } => {
                self.0.print(&format!(
                    "\nOpen this URL in your browser:\n{verification_uri}"
                ));
                self.0.print(&format!("Enter code: {user_code}"));
            }
            AuthEvent::Info { message, .. } | AuthEvent::Progress { message } => {
                self.0.print(&message);
            }
        }
    }
}

fn answer_prompt(terminal: &Terminal, prompt: AuthPrompt) -> Result<String, AuthError> {
    match prompt {
        AuthPrompt::Select { message, options } => {
            terminal.print(&format!("\n{message}"));
            for (index, option) in options.iter().enumerate() {
                terminal.print(&format!("  {}. {}", index + 1, option.label));
            }
            let answer = terminal.ask(&format!("Enter number (1-{}): ", options.len()));
            let choice = answer
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|number| number.checked_sub(1))
                .and_then(|index| options.into_iter().nth(index));
            choice
                .map(|option| option.id)
                .ok_or_else(|| AuthError::new(AuthErrorKind::Auth, "Invalid selection"))
        }
        AuthPrompt::Text {
            message,
            placeholder,
        }
        | AuthPrompt::Secret {
            message,
            placeholder,
        } => Ok(terminal.ask(&question(&message, placeholder.as_deref()))),
        AuthPrompt::ManualCode {
            message,
            placeholder,
        } => Ok(terminal.ask(&question(&message, Some(&placeholder)))),
    }
}

fn question(message: &str, placeholder: Option<&str>) -> String {
    match placeholder.filter(|text| !text.is_empty()) {
        Some(placeholder) => format!("{message} ({placeholder}): "),
        None => format!("{message}: "),
    }
}

fn oauth_providers(providers: &[Arc<dyn Provider>]) -> Vec<&Arc<dyn Provider>> {
    providers
        .iter()
        .filter(|provider| provider.auth().oauth.is_some())
        .collect()
}

fn load_auth(path: &std::path::Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

fn save_auth(path: &std::path::Path, auth: &Map<String, Value>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    let text = serde_json::to_string_pretty(auth).map_err(std::io::Error::other)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

fn device_id() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

async fn login(
    context: &CliContext,
    terminal: &Arc<Terminal>,
    provider_id: &str,
) -> Result<(), String> {
    let provider = oauth_providers(&context.providers)
        .into_iter()
        .find(|provider| provider.id() == provider_id)
        .ok_or_else(|| format!("Unknown provider: {provider_id}"))?;
    let oauth = provider
        .auth()
        .oauth
        .clone()
        .ok_or_else(|| format!("Unknown provider: {provider_id}"))?;
    let interaction = CliInteraction(terminal.clone());
    let new_device_id = || device_id();
    let credential = oauth
        .login(
            &interaction,
            LoginOptions {
                get_device_id: Some(&new_device_id),
                agent_name: None,
            },
            &CancellationToken::new(),
        )
        .await
        .map_err(|error| error.message)?;
    let mut auth = load_auth(&context.auth_file);
    auth.insert(
        provider_id.to_owned(),
        serde_json::to_value(&credential).map_err(|error| error.to_string())?,
    );
    save_auth(&context.auth_file, &auth).map_err(|error| error.to_string())?;
    terminal.print(&format!("\nCredentials saved to {AUTH_FILE}"));
    Ok(())
}

pub async fn run(args: &[String], context: CliContext) -> Result<(), String> {
    let terminal = Arc::new(Terminal {
        input: Mutex::new(Box::new(std::io::empty())),
        output: Mutex::new(Box::new(std::io::sink())),
    });
    let mut context = context;
    *terminal
        .input
        .lock()
        .unwrap_or_else(PoisonError::into_inner) =
        std::mem::replace(&mut context.input, Box::new(std::io::empty()));
    *terminal
        .output
        .lock()
        .unwrap_or_else(PoisonError::into_inner) =
        std::mem::replace(&mut context.output, Box::new(std::io::sink()));
    let providers = oauth_providers(&context.providers);
    let command = args.first().map(String::as_str);
    match command {
        None | Some("help" | "--help" | "-h") => {
            let list = providers
                .iter()
                .map(|provider| format!("  {:<20} {}", provider.id(), provider.name()))
                .collect::<Vec<_>>()
                .join("\n");
            terminal.print(&format!(
                "Usage: npx @earendil-works/pi-ai <command> [provider]\n\nCommands:\n  login [provider]  Login to an OAuth provider\n  list              List available providers\n\nProviders:\n{list}"
            ));
            Ok(())
        }
        Some("list") => {
            for provider in providers {
                terminal.print(&format!("{:<20} {}", provider.id(), provider.name()));
            }
            Ok(())
        }
        Some("login") => {
            let provider_id = match args.get(1) {
                Some(id) => Some(id.clone()),
                None => {
                    for (index, provider) in providers.iter().enumerate() {
                        terminal.print(&format!("  {}. {}", index + 1, provider.name()));
                    }
                    let answer = terminal.ask(&format!("Enter number (1-{}): ", providers.len()));
                    answer
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|number| number.checked_sub(1))
                        .and_then(|index| providers.get(index))
                        .map(|provider| provider.id().to_owned())
                }
            };
            let provider_id = provider_id
                .filter(|id| providers.iter().any(|provider| provider.id() == id))
                .ok_or_else(|| {
                    format!(
                        "Unknown provider: {}",
                        args.get(1).map(String::as_str).unwrap_or_default()
                    )
                })?;
            drop(providers);
            login(&context, &terminal, &provider_id).await
        }
        Some(other) => Err(format!("Unknown command: {other}")),
    }
}
