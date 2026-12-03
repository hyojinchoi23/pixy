use std::{ffi::OsStr, io, path::Path, process::Stdio, sync::Arc, time::Duration};

#[cfg(windows)]
use std::{path::PathBuf, process::Command as StdCommand};

use indexmap::IndexMap;
use pixy_ai::{auth::types::AuthContext, types::ProviderEnv};

use super::session_environment::SessionEnvironment;
use crate::utils::{
    platform::HostPlatform,
    shell::{
        CommandTransport, SHELL_COMMAND_ENV_VAR, ShellConfig, ShellContext, SystemShellProbe,
        get_shell_config,
    },
};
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

    pub(super) fn command_env(&self) -> Vec<(String, String)> {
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

fn blocking_command_output(
    command: &str,
    cwd: &Path,
    environment: &SessionEnvironment,
) -> Option<String> {
    let probe = SystemShellProbe::for_session(environment);
    blocking_command_output_with(
        command,
        cwd,
        environment,
        &ShellContext {
            platform: HostPlatform::current(),
            environment,
            probe: &probe,
        },
    )
}

fn blocking_command_output_with(
    command: &str,
    cwd: &Path,
    environment: &SessionEnvironment,
    context: &ShellContext<'_>,
) -> Option<String> {
    let env = environment.env_vars();
    if context.platform.is_windows()
        && let Ok(config) = get_shell_config(context, None)
    {
        match run_configured_blocking(&config, command, cwd, &env) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => return result.ok().flatten(),
        }
    }
    let mut shell = if cfg!(windows) {
        let mut shell = std::process::Command::new("cmd.exe");
        shell.args(["/d", "/s", "/c"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            shell.raw_arg(format!("\"{command}\""));
        }
        shell
    } else {
        let mut shell = std::process::Command::new("/bin/sh");
        shell.args(["-c", command]);
        shell
    };
    shell.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    run_blocking(shell, None, cwd).ok().flatten()
}

fn run_configured_blocking(
    config: &ShellConfig,
    command: &str,
    cwd: &Path,
    env: &[(String, String)],
) -> io::Result<Option<String>> {
    let transport = config.command_transport.unwrap_or(CommandTransport::Argv);
    let mut shell = std::process::Command::new(&config.shell);
    shell
        .args(&config.args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    let input = match transport {
        CommandTransport::Argv => {
            shell.arg(command);
            None
        }
        CommandTransport::Env => {
            shell.env(SHELL_COMMAND_ENV_VAR, command);
            None
        }
        CommandTransport::Stdin => Some(command),
    };
    run_blocking(shell, input, cwd)
}

fn run_blocking(
    mut shell: std::process::Command,
    input: Option<&str>,
    cwd: &Path,
) -> io::Result<Option<String>> {
    use std::io::{Read, Write};

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        shell.creation_flags(0x08000000);
    }
    let mut child = shell
        .current_dir(cwd)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let writer = match (input, child.stdin.take()) {
        (Some(input), Some(mut stdin)) => {
            let input = input.to_owned();
            Some(std::thread::spawn(move || {
                let _ = stdin.write_all(input.as_bytes());
            }))
        }
        _ => None,
    };
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing command stdout"))?;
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
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let Ok(bytes) = reader.join() else {
        return Ok(None);
    };
    if !success || bytes.len() as u64 > MAX_OUTPUT {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&bytes);
    let text =
        text.trim_matches(|ch: char| ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}'));
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

pub fn resolve_config_value_or_throw(
    config: &str,
    description: &str,
    environment: &SessionEnvironment,
) -> Result<String, String> {
    let resolved = match config.strip_prefix('!') {
        Some(command) => blocking_command_output(command, environment.cwd(), environment),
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

#[cfg(test)]
#[path = "../../tests/internal/resolve_config_value.rs"]
mod tests;

#[cfg(all(test, unix))]
mod shell_command_tests {
    use std::time::Duration;

    use super::*;
    use crate::utils::shell::{ProbeOutput, ShellProbe};

    struct Probe {
        existing: Vec<String>,
    }

    impl ShellProbe for Probe {
        fn path_exists(&self, path: &str) -> bool {
            self.existing.iter().any(|existing| existing == path)
        }

        fn run(&self, _program: &str, _args: &[&str], _timeout: Duration) -> ProbeOutput {
            ProbeOutput::default()
        }
    }

    fn environment(variables: &[(&str, &str)]) -> SessionEnvironment {
        let variables: Vec<(String, String)> = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let lookup = variables.clone();
        SessionEnvironment::new("/", "/", move |name| {
            lookup
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        })
        .with_env_snapshot(variables)
    }

    fn shell(args: &[&str], transport: Option<CommandTransport>) -> ShellConfig {
        ShellConfig {
            shell: "/bin/sh".into(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            command_transport: transport,
        }
    }

    #[test]
    fn a_configured_shell_receives_the_command_by_its_transport() {
        let env = [("PI_TEST_VALUE".to_owned(), "from-env".to_owned())];
        let command = "printf '%s' \"$PI_TEST_VALUE\"";
        let runner =
            ": \"${PI_BASH_COMMAND?missing}\"; eval -- \"unset PI_BASH_COMMAND; $PI_BASH_COMMAND\"";
        for config in [
            shell(&["-c"], None),
            shell(&["-c", runner], Some(CommandTransport::Env)),
            shell(&["-s"], Some(CommandTransport::Stdin)),
        ] {
            let output = run_configured_blocking(&config, command, Path::new("/"), &env).unwrap();
            assert_eq!(output.as_deref(), Some("from-env"), "{config:?}");
        }
    }

    #[test]
    fn a_missing_configured_shell_is_reported_as_not_found() {
        let config = ShellConfig {
            shell: "/nonexistent/pixy-bash".into(),
            args: vec!["-c".into()],
            command_transport: None,
        };
        let error = run_configured_blocking(&config, "true", Path::new("/"), &[]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_windows_command_falls_back_to_the_default_shell_when_the_configured_shell_cannot_start() {
        let environment = environment(&[
            ("ProgramFiles", "C:\\Program Files"),
            ("PATH", "/usr/bin:/bin"),
        ]);
        let missing = Probe {
            existing: Vec::new(),
        };
        let found = Probe {
            existing: vec!["C:\\Program Files\\Git\\bin\\bash.exe".into()],
        };
        for probe in [&missing, &found] {
            let output = blocking_command_output_with(
                "printf '%s' fallback",
                Path::new("/"),
                &environment,
                &ShellContext {
                    platform: HostPlatform::Win32,
                    environment: &environment,
                    probe,
                },
            );
            assert_eq!(output.as_deref(), Some("fallback"));
        }
    }

    #[test]
    fn a_stdin_command_larger_than_the_pipe_does_not_block_reading_the_output() {
        let config = shell(
            &[
                "-c",
                "head -c 200000 /dev/zero | tr '\\0' x; cat >/dev/null",
            ],
            Some(CommandTransport::Stdin),
        );
        let command = "#".repeat(400_000);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(run_configured_blocking(
                &config,
                &command,
                Path::new("/"),
                &[],
            ));
        });
        let output = finished
            .recv_timeout(Duration::from_secs(20))
            .expect("the command must finish")
            .unwrap();
        assert_eq!(output.map(|text| text.len()), Some(200_000));
    }
}
