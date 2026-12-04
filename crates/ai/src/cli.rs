use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use pixy_identity::CLI_AI_USAGE_COMMAND;
use serde_json::{Map, Value};
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    auth::context::EnvContext,
    auth::types::{
        AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        Credential, LoginOptions,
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

struct PromptInput {
    reader: Arc<Mutex<Box<dyn BufRead + Send>>>,
    pending: Option<oneshot::Receiver<io::Result<String>>>,
}

impl PromptInput {
    async fn read_line(&mut self) -> io::Result<String> {
        let pending = match &mut self.pending {
            Some(pending) => pending,
            slot @ None => {
                let (send, receive) = oneshot::channel();
                let reader = self.reader.clone();
                std::thread::Builder::new()
                    .name("pixy-ai-input".to_owned())
                    .spawn(move || {
                        let mut line = String::new();
                        let result = reader
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .read_line(&mut line)
                            .map(|_| line);
                        let _ = send.send(result);
                    })?;
                slot.insert(receive)
            }
        };
        let answer = pending.await;
        self.pending = None;
        answer.map_err(io::Error::other)?
    }
}

struct Terminal {
    input: AsyncMutex<PromptInput>,
    output: Mutex<Box<dyn Write + Send>>,
}

impl Terminal {
    fn print(&self, text: &str) {
        let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(output, "{text}");
        let _ = output.flush();
    }

    async fn ask(&self, question: &str, signal: &CancellationToken) -> Result<String, AuthError> {
        if signal.is_cancelled() {
            return Err(AuthError::cancelled());
        }
        {
            let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = write!(output, "{question}");
            let _ = output.flush();
        }
        let line = tokio::select! {
            biased;
            () = signal.cancelled() => return Err(AuthError::cancelled()),
            line = async { self.input.lock().await.read_line().await } => line?,
        };
        Ok(line.trim_end_matches(['\n', '\r']).to_owned())
    }
}

struct CliInteraction(Arc<Terminal>);

impl AuthInteraction for CliInteraction {
    fn prompt(&self, prompt: AuthPrompt, signal: CancellationToken) -> AuthFuture<'_, String> {
        Box::pin(async move { answer_prompt(&self.0, prompt, &signal).await })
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

async fn answer_prompt(
    terminal: &Terminal,
    prompt: AuthPrompt,
    signal: &CancellationToken,
) -> Result<String, AuthError> {
    match prompt {
        AuthPrompt::Select { message, options } => {
            terminal.print(&format!("\n{message}"));
            for (index, option) in options.iter().enumerate() {
                terminal.print(&format!("  {}. {}", index + 1, option.label));
            }
            let answer = terminal
                .ask(&format!("Enter number (1-{}): ", options.len()), signal)
                .await?;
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
        } => {
            terminal
                .ask(&question(&message, placeholder.as_deref()), signal)
                .await
        }
        AuthPrompt::ManualCode {
            message,
            placeholder,
        } => {
            terminal
                .ask(&question(&message, Some(&placeholder)), signal)
                .await
        }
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

fn load_auth(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

fn save_auth(path: &Path, auth: &Map<String, Value>) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    let text = serde_json::to_string_pretty(auth).map_err(io::Error::other)?;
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
    providers: &[Arc<dyn Provider>],
    auth_file: &Path,
    terminal: &Arc<Terminal>,
    provider_id: &str,
) -> Result<(), String> {
    let provider = oauth_providers(providers)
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
    let mut auth = load_auth(auth_file);
    auth.insert(
        provider_id.to_owned(),
        serde_json::to_value(Credential::OAuth(credential)).map_err(|error| error.to_string())?,
    );
    save_auth(auth_file, &auth).map_err(|error| error.to_string())?;
    terminal.print(&format!("\nCredentials saved to {AUTH_FILE}"));
    Ok(())
}

pub async fn run(args: &[String], context: CliContext) -> Result<(), String> {
    let CliContext {
        providers,
        input,
        output,
        auth_file,
    } = context;
    let terminal = Arc::new(Terminal {
        input: AsyncMutex::new(PromptInput {
            reader: Arc::new(Mutex::new(input)),
            pending: None,
        }),
        output: Mutex::new(output),
    });
    let oauth = oauth_providers(&providers);
    let command = args.first().map(String::as_str);
    match command {
        None | Some("help" | "--help" | "-h") => {
            let list = oauth
                .iter()
                .map(|provider| format!("  {:<20} {}", provider.id(), provider.name()))
                .collect::<Vec<_>>()
                .join("\n");
            terminal.print(&format!(
                "Usage: {CLI_AI_USAGE_COMMAND} <command> [provider]\n\nCommands:\n  login [provider]  Login to an OAuth provider\n  list              List available providers\n\nProviders:\n{list}"
            ));
            Ok(())
        }
        Some("list") => {
            for provider in oauth {
                terminal.print(&format!("{:<20} {}", provider.id(), provider.name()));
            }
            Ok(())
        }
        Some("login") => {
            let provider_id = match args.get(1) {
                Some(id) => Some(id.clone()),
                None => {
                    for (index, provider) in oauth.iter().enumerate() {
                        terminal.print(&format!("  {}. {}", index + 1, provider.name()));
                    }
                    let answer = terminal
                        .ask(
                            &format!("Enter number (1-{}): ", oauth.len()),
                            &CancellationToken::new(),
                        )
                        .await
                        .map_err(|error| error.message)?;
                    answer
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|number| number.checked_sub(1))
                        .and_then(|index| oauth.get(index))
                        .map(|provider| provider.id().to_owned())
                }
            };
            let provider_id = provider_id
                .filter(|id| oauth.iter().any(|provider| provider.id() == id))
                .ok_or_else(|| {
                    format!(
                        "Unknown provider: {}",
                        args.get(1).map(String::as_str).unwrap_or_default()
                    )
                })?;
            login(&providers, &auth_file, &terminal, &provider_id).await
        }
        Some(other) => Err(format!("Unknown command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Read, sync::mpsc, time::Duration};

    use super::*;

    struct WaitingInput {
        started: Option<oneshot::Sender<()>>,
        eof: mpsc::Receiver<()>,
    }

    impl Read for WaitingInput {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            if let Some(started) = self.started.take() {
                let _ = started.send(());
                let _ = self.eof.recv();
            }
            Ok(0)
        }
    }

    #[test]
    fn cancelling_manual_oauth_input_allows_runtime_exit_without_enter_or_eof() {
        let (enter, eof) = mpsc::channel();
        let (exited, exit) = mpsc::channel();
        let cli = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let (started, reading) = oneshot::channel();
                let interaction = CliInteraction(Arc::new(Terminal {
                    input: AsyncMutex::new(PromptInput {
                        reader: Arc::new(Mutex::new(Box::new(io::BufReader::new(WaitingInput {
                            started: Some(started),
                            eof,
                        })))),
                        pending: None,
                    }),
                    output: Mutex::new(Box::new(io::sink())),
                }));
                let signal = CancellationToken::new();
                let mut manual = interaction.prompt(
                    AuthPrompt::ManualCode {
                        message: "Code".to_owned(),
                        placeholder: String::new(),
                    },
                    signal.clone(),
                );
                tokio::select! {
                    result = &mut manual => panic!("manual input finished first: {result:?}"),
                    result = reading => result.unwrap(),
                }
                signal.cancel();
                let error = manual.await.expect_err("cancelled manual input");
                assert_eq!(error.kind, AuthErrorKind::Cancelled);
            });
            drop(runtime);
            exited.send(()).unwrap();
        });

        let exited_before_input = exit.recv_timeout(Duration::from_secs(3));
        let _ = enter.send(());
        cli.join().unwrap();
        exited_before_input.expect("CLI runtime exited while stdin was still open");
    }
}
