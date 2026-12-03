use std::{ffi::OsStr, io, path::Path, process::Stdio, sync::Arc, time::Duration};

#[cfg(windows)]
use std::{path::PathBuf, process::Command as StdCommand};

use indexmap::IndexMap;
use pixy_ai::{auth::types::AuthContext, types::ProviderEnv};

use super::session_environment::SessionEnvironment;
use tokio::{io::AsyncReadExt, process::Command, sync::Mutex, time::timeout};

const CACHE_LIMIT: usize = 128;
const MAX_OUTPUT: u64 = 1024 * 1024;

pub(super) struct ConfigValues {
    context: Arc<dyn AuthContext>,
    cache: Mutex<IndexMap<String, Option<String>>>,
    environment: Option<SessionEnvironment>,
}

impl ConfigValues {
    pub(super) fn new(context: Arc<dyn AuthContext>) -> Self {
        Self {
            context,
            cache: Mutex::default(),
            environment: None,
        }
    }

    pub(super) fn with_environment(mut self, environment: SessionEnvironment) -> Self {
        self.environment = Some(environment);
        self
    }

    pub(super) fn context(&self) -> Arc<dyn AuthContext> {
        self.context.clone()
    }

    fn command_env(&self) -> Vec<(String, String)> {
        self.environment
            .as_ref()
            .map(SessionEnvironment::env_vars)
            .unwrap_or_default()
    }

    fn command_cwd<'a>(&'a self, cwd: Option<&'a Path>) -> Option<&'a Path> {
        cwd.or_else(|| self.environment.as_ref().map(SessionEnvironment::cwd))
    }

    pub(super) async fn resolve(
        &self,
        config: &str,
        env: Option<&ProviderEnv>,
        cwd: Option<&Path>,
    ) -> Option<String> {
        let Some(command) = config.strip_prefix('!') else {
            return resolve_template(config, |name| {
                env.and_then(|env| env.get(name))
                    .filter(|value| !value.is_empty())
                    .cloned()
                    .or_else(|| self.context.raw_env(name))
                    .filter(|value| !value.is_empty())
            });
        };
        let mut cache = self.cache.lock().await;
        if let Some(value) = cache.get(command) {
            return value.clone();
        }
        let output = run_shell_command(
            command,
            self.command_cwd(cwd),
            &self.command_env(),
            &*self.context,
        )
        .await;
        if cache.len() == CACHE_LIMIT {
            cache.shift_remove_index(0);
        }
        cache.insert(command.to_owned(), output.clone());
        output
    }

    pub(super) async fn resolve_uncached(
        &self,
        config: &str,
        env: Option<&ProviderEnv>,
        cwd: &Path,
    ) -> Option<String> {
        if let Some(command) = config.strip_prefix('!') {
            return run_shell_command(command, Some(cwd), &self.command_env(), &*self.context)
                .await;
        }
        self.resolve(config, env, Some(cwd)).await
    }

    pub(super) async fn clear(&self, config: &str) {
        if let Some(command) = config.strip_prefix('!') {
            self.cache.lock().await.shift_remove(command);
        }
    }
}

pub(super) fn is_command_config_value(config: &str) -> bool {
    config.starts_with('!')
}

fn env_name_len(value: &str) -> usize {
    if !value
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
    {
        return 0;
    }
    value
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count()
}

pub(super) fn config_value_env_var_names(config: &str) -> Vec<String> {
    let mut names = indexmap::IndexSet::new();
    if !is_command_config_value(config) {
        let _: Option<String> = resolve_template(config, |name| {
            names.insert(name.to_owned());
            Some(String::new())
        });
    }
    names.into_iter().collect()
}

fn resolve_template(
    mut input: &str,
    mut env: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    let mut output = String::new();
    while let Some((literal, suffix)) = input.split_once('$') {
        output.push_str(literal);
        if suffix.starts_with(['$', '!']) {
            output.push_str(&suffix[..1]);
            input = &suffix[1..];
        } else if let Some((name, rest)) = suffix.strip_prefix('{').and_then(|s| s.split_once('}'))
        {
            if !name.is_empty() && env_name_len(name) == name.len() {
                output.push_str(&env(name)?);
            } else {
                output.push('$');
                output.push_str(&suffix[..name.len() + 2]);
            }
            input = rest;
        } else {
            let len = env_name_len(suffix);
            if len == 0 {
                output.push('$');
            } else {
                output.push_str(&env(&suffix[..len])?);
            }
            input = &suffix[len..];
        }
    }
    output.push_str(input);
    Some(output)
}

fn session_command(program: impl AsRef<OsStr>, env: &[(String, String)]) -> Command {
    let mut command = Command::new(program);
    command.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    command
}

async fn command_output(
    mut command: Command,
    cwd: Option<&Path>,
    deadline: Duration,
    input: Option<&str>,
) -> io::Result<Option<String>> {
    use tokio::io::AsyncWriteExt;

    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing command stdout"))?
        .take(MAX_OUTPUT + 1);
    let stdin = child.stdin.take();
    let result = timeout(deadline, async {
        let mut bytes = Vec::new();
        let write_input = async {
            if let (Some(input), Some(mut stdin)) = (input, stdin) {
                stdin.write_all(input.as_bytes()).await?;
            }
            Ok::<(), io::Error>(())
        };
        tokio::try_join!(write_input, stdout.read_to_end(&mut bytes))?;
        if bytes.len() as u64 > MAX_OUTPUT || !child.wait().await?.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&bytes);
        let text = text
            .trim_matches(|ch: char| ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}'));
        Ok((!text.is_empty()).then(|| text.to_owned()))
    })
    .await;
    result.unwrap_or(Ok(None))
}

#[cfg(unix)]
async fn run_shell_command(
    command: &str,
    cwd: Option<&Path>,
    env: &[(String, String)],
    _context: &dyn AuthContext,
) -> Option<String> {
    let mut shell = session_command("/bin/sh", env);
    shell.args(["-c", command]);
    command_output(shell, cwd, Duration::from_secs(10), None)
        .await
        .ok()
        .flatten()
}

#[cfg(windows)]
async fn run_shell_command(
    command: &str,
    cwd: Option<&Path>,
    env: &[(String, String)],
    context: &dyn AuthContext,
) -> Option<String> {
    use std::os::windows::process::CommandExt;

    let deadline = Duration::from_secs(10);
    if let Some(bash) = find_windows_bash(cwd, env, context).await {
        let path = bash
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        let system = context
            .raw_env("SystemRoot")
            .map(|root| root.replace('/', "\\").to_ascii_lowercase());
        let legacy_wsl = if let Some(root) = system {
            ["System32", "Sysnative"].iter().any(|dir| {
                Path::new(&root)
                    .join(dir.to_ascii_lowercase())
                    .join("bash.exe")
                    == Path::new(&path)
            })
        } else {
            path.ends_with(":\\windows\\system32\\bash.exe")
                || path.ends_with(":\\windows\\sysnative\\bash.exe")
        };
        let mut shell = session_command(bash, env);
        let input = if legacy_wsl {
            shell.arg("-s");
            Some(command)
        } else {
            if path.split('\\').any(|part| part == "windowsapps") {
                shell.args(["-c", command]);
            } else {
                shell
                    .args(["-c", ": \"${PI_BASH_COMMAND?pi: the command was not passed in PI_BASH_COMMAND}\"; eval -- \"unset PI_BASH_COMMAND; $PI_BASH_COMMAND\""])
                    .env("PI_BASH_COMMAND", command);
            }
            None
        };
        match command_output(shell, cwd, deadline, input).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => return result.ok().flatten(),
        }
    }
    let mut shell = StdCommand::new(
        context
            .raw_env("ComSpec")
            .unwrap_or_else(|| "cmd.exe".into()),
    );
    shell
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .args(["/d", "/s", "/c"])
        .raw_arg(format!("\"{command}\""));
    command_output(Command::from(shell), cwd, deadline, None)
        .await
        .ok()
        .flatten()
}

#[cfg(windows)]
async fn find_windows_bash(
    cwd: Option<&Path>,
    env: &[(String, String)],
    context: &dyn AuthContext,
) -> Option<PathBuf> {
    let known = ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(|name| context.raw_env(name))
        .map(|program_files| {
            PathBuf::from(program_files)
                .join("Git")
                .join("bin")
                .join("bash.exe")
        })
        .find(|path| path.exists());
    if known.is_some() {
        return known;
    }

    if let Some(git) = windows_where("git.exe", cwd, env).await {
        let mut command = session_command(git, env);
        command.args(["var", "GIT_SHELL_PATH"]);
        if let Ok(Some(shell)) = command_output(command, cwd, Duration::from_secs(5), None).await {
            let shell = PathBuf::from(shell);
            let tail: Vec<_> = shell
                .components()
                .rev()
                .take(3)
                .map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
                .collect();
            if tail == ["sh.exe", "bin", "usr"]
                && let Some(root) = shell.ancestors().nth(3)
            {
                let bash = root.join("bin").join("bash.exe");
                if bash.exists() {
                    return Some(bash);
                }
            }
        }
    }
    windows_where("bash.exe", cwd, env).await
}

#[cfg(windows)]
async fn windows_where(
    executable: &str,
    cwd: Option<&Path>,
    env: &[(String, String)],
) -> Option<PathBuf> {
    let mut command = session_command("where.exe", env);
    command.arg(executable);
    let output = command_output(command, cwd, Duration::from_secs(5), None)
        .await
        .ok()??;
    output.lines().next().map(PathBuf::from)
}

fn is_set(value: Option<String>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

fn describe_failure(config: &str, description: &str, env: &SessionEnvironment) -> String {
    if let Some(command) = config.strip_prefix('!') {
        return format!("Failed to resolve {description} from shell command: {command}");
    }
    let missing: Vec<String> = config_value_env_var_names(config)
        .into_iter()
        .filter(|name| !is_set(env.env(name)))
        .collect();
    match missing.as_slice() {
        [] => format!("Failed to resolve {description}"),
        [name] => format!("Failed to resolve {description} from environment variable: {name}"),
        names => format!(
            "Failed to resolve {description} from environment variables: {}",
            names.join(", ")
        ),
    }
}

fn blocking_command_output(command: &str, cwd: &Path, env: &[(String, String)]) -> Option<String> {
    use std::io::Read;

    let mut shell = if cfg!(windows) {
        let mut shell = std::process::Command::new("cmd.exe");
        shell.args(["/d", "/s", "/c"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            shell.raw_arg(format!("\"{command}\""));
            shell.creation_flags(0x08000000);
        }
        shell
    } else {
        let mut shell = std::process::Command::new("/bin/sh");
        shell.args(["-c", command]);
        shell
    };
    let mut child = shell
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(MAX_OUTPUT + 1).read_to_end(&mut bytes);
        bytes
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let bytes = reader.join().ok()?;
    if !success || bytes.len() as u64 > MAX_OUTPUT {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let text =
        text.trim_matches(|ch: char| ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}'));
    (!text.is_empty()).then(|| text.to_owned())
}

pub fn resolve_config_value_or_throw(
    config: &str,
    description: &str,
    environment: &SessionEnvironment,
) -> Result<String, String> {
    let resolved = match config.strip_prefix('!') {
        Some(command) => {
            blocking_command_output(command, environment.cwd(), &environment.env_vars())
        }
        None => resolve_template(config, |name| {
            environment.env(name).filter(|value| !value.is_empty())
        }),
    };
    resolved.ok_or_else(|| describe_failure(config, description, environment))
}

pub fn resolve_headers_or_throw(
    headers: &IndexMap<String, String>,
    description: &str,
    environment: &SessionEnvironment,
) -> Result<Option<IndexMap<String, String>>, String> {
    let mut resolved = IndexMap::new();
    for (key, value) in headers {
        resolved.insert(
            key.clone(),
            resolve_config_value_or_throw(
                value,
                &format!("{description} header \"{key}\""),
                environment,
            )?,
        );
    }
    Ok((!resolved.is_empty()).then_some(resolved))
}
