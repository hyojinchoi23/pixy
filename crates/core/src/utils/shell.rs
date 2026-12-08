use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};

use pixy_identity::{
    ENV_BASH_COMMAND, EnvKey, SHELL_COMMAND_ERROR_PREFIX,
    product_env::{ChildMetadata, serialize_child_env},
};

use super::{platform::HostPlatform, win32_path};
use crate::{config::get_bin_dir, core::session_environment::SessionEnvironment};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandTransport {
    Argv,
    Stdin,
    Env,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellConfig {
    pub shell: String,
    pub args: Vec<String>,
    /// How the command reaches the shell: appended to `args` (default), written to stdin, or set in
    /// `SHELL_COMMAND_ENV_VAR`.
    pub command_transport: Option<CommandTransport>,
}

/// Environment variable that carries the command when `command_transport` is `Env`.
pub const SHELL_COMMAND_ENV_VAR: &str = ENV_BASH_COMMAND;

pub const POWERSHELL_ARGS: [&str; 5] = [
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-Command",
];

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ShellError(pub String);

#[derive(Clone, Debug, Default)]
pub struct ProbeOutput {
    pub status: Option<i32>,
    pub stdout: Option<String>,
}

/// Filesystem and process probes used to locate shells, replaceable for tests.
pub trait ShellProbe: Send + Sync {
    fn path_exists(&self, path: &str) -> bool;
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> ProbeOutput;
}

pub struct SystemShellProbe {
    env: Vec<(String, String)>,
    cwd: PathBuf,
}

impl SystemShellProbe {
    pub fn for_session(environment: &SessionEnvironment) -> Self {
        Self {
            env: environment.env_vars(),
            cwd: environment.cwd().to_path_buf(),
        }
    }
}

impl ShellProbe for SystemShellProbe {
    fn path_exists(&self, path: &str) -> bool {
        let path = Path::new(path);
        if cfg!(unix) {
            path.exists()
        } else {
            std::fs::symlink_metadata(path).is_ok() || path.exists()
        }
    }

    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> ProbeOutput {
        let Ok(mut child) = Command::new(program)
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return ProbeOutput::default();
        };
        let started = std::time::Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if started.elapsed() >= timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return ProbeOutput::default();
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => return ProbeOutput::default(),
            }
        }
        match child.wait_with_output() {
            Ok(output) => ProbeOutput {
                status: output.status.code(),
                stdout: Some(String::from_utf8_lossy(&output.stdout).into_owned()),
            },
            Err(_) => ProbeOutput::default(),
        }
    }
}

pub struct ShellContext<'a> {
    pub platform: HostPlatform,
    pub environment: &'a SessionEnvironment,
    pub probe: &'a dyn ShellProbe,
}

fn env_value(context: &ShellContext<'_>, name: &str) -> Option<String> {
    context
        .environment
        .env(name)
        .filter(|value| !value.is_empty())
}

fn first_line(text: &str) -> &str {
    let trimmed = super::text::trim_js(text);
    trimmed
        .split('\n')
        .next()
        .unwrap_or("")
        .trim_end_matches('\r')
}

fn is_drive_rooted(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn is_legacy_wsl_bash_path(context: &ShellContext<'_>, path: &str) -> bool {
    let normalized = win32_path::normalize(path).to_lowercase();
    if let Some(system_root) = env_value(context, "SystemRoot") {
        if !is_drive_rooted(&system_root) {
            return false;
        }
        return ["System32", "Sysnative"].iter().any(|directory| {
            normalized == win32_path::join(&[&system_root, directory, "bash.exe"]).to_lowercase()
        });
    }
    let bytes = normalized.as_bytes();
    bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && normalized[1..].starts_with(":\\windows\\")
        && matches!(
            &normalized[11..],
            "system32\\bash.exe" | "sysnative\\bash.exe"
        )
}

pub(crate) fn bash_command_env(command: String) -> impl Iterator<Item = (&'static str, String)> {
    serialize_child_env(ChildMetadata::BashCommand(command), EnvKey::name)
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
}

pub(crate) fn windows_env_command_runner() -> String {
    format!(
        ": \"${{{v}?{SHELL_COMMAND_ERROR_PREFIX} the command was not passed in {v}}}\"; eval -- \"unset {v}; ${v}\"",
        v = SHELL_COMMAND_ENV_VAR
    )
}

fn is_windows_bash_path(path: &str) -> bool {
    let normalized = win32_path::normalize(path).to_lowercase();
    let mut segments: Vec<&str> = normalized.split('\\').collect();
    let name = segments.pop().unwrap_or("");
    (name == "bash.exe" || name == "bash") && !segments.contains(&"windowsapps")
}

fn get_bash_shell_config(context: &ShellContext<'_>, shell: &str) -> ShellConfig {
    if is_legacy_wsl_bash_path(context, shell) {
        return ShellConfig {
            shell: shell.to_owned(),
            args: vec!["-s".into()],
            command_transport: Some(CommandTransport::Stdin),
        };
    }
    if context.platform.is_windows() && is_windows_bash_path(shell) {
        return ShellConfig {
            shell: shell.to_owned(),
            args: vec!["-c".into(), windows_env_command_runner()],
            command_transport: Some(CommandTransport::Env),
        };
    }
    ShellConfig {
        shell: shell.to_owned(),
        args: vec!["-c".into()],
        command_transport: None,
    }
}

fn find_executable_on_path(context: &ShellContext<'_>, executable: &str) -> Option<String> {
    let timeout = Duration::from_millis(5000);
    if context.platform.is_windows() {
        let result = context.probe.run("where", &[executable], timeout);
        if result.status == Some(0)
            && let Some(stdout) = result.stdout.as_deref().filter(|stdout| !stdout.is_empty())
        {
            let first_match = first_line(stdout);
            if !first_match.is_empty() && context.probe.path_exists(first_match) {
                return Some(first_match.to_owned());
            }
        }
        return None;
    }
    let result = context.probe.run("which", &[executable], timeout);
    if result.status == Some(0)
        && let Some(stdout) = result.stdout.as_deref().filter(|stdout| !stdout.is_empty())
    {
        let first_match = first_line(stdout);
        if !first_match.is_empty() {
            return Some(first_match.to_owned());
        }
    }
    None
}

fn find_git_bash_of_git_on_path(context: &ShellContext<'_>) -> Option<String> {
    const SUFFIX: &str = "usr\\bin\\sh.exe";
    let git = find_executable_on_path(context, "git.exe")?;
    let result = context.probe.run(
        &git,
        &["var", "GIT_SHELL_PATH"],
        Duration::from_millis(5000),
    );
    if result.status != Some(0) {
        return None;
    }
    let git_shell = win32_path::normalize(super::text::trim_js(result.stdout.as_deref()?));
    if !git_shell.to_lowercase().ends_with(&format!("\\{SUFFIX}")) {
        return None;
    }
    let root = &git_shell[..git_shell.len() - SUFFIX.len()];
    let bash = win32_path::join(&[root, "bin", "bash.exe"]);
    context.probe.path_exists(&bash).then_some(bash)
}

/// Resolve shell configuration based on platform and an optional explicit shell path.
///
/// Resolution order:
/// 1. User-specified shell path
/// 2. On Windows: Git Bash in known locations, then Git Bash of git on PATH, then bash on PATH
/// 3. On Unix: /bin/bash, then bash on PATH, then fallback to sh
pub fn get_shell_config(
    context: &ShellContext<'_>,
    custom_shell_path: Option<&str>,
) -> Result<ShellConfig, ShellError> {
    if let Some(custom) = custom_shell_path.filter(|path| !path.is_empty()) {
        if context.probe.path_exists(custom) {
            return Ok(get_bash_shell_config(context, custom));
        }
        return Err(ShellError(format!("Custom shell path not found: {custom}")));
    }

    if context.platform.is_windows() {
        let mut paths: Vec<String> = Vec::new();
        if let Some(program_files) = env_value(context, "ProgramFiles") {
            paths.push(format!("{program_files}\\Git\\bin\\bash.exe"));
        }
        if let Some(program_files_x86) = env_value(context, "ProgramFiles(x86)") {
            paths.push(format!("{program_files_x86}\\Git\\bin\\bash.exe"));
        }
        for path in &paths {
            if context.probe.path_exists(path) {
                return Ok(get_bash_shell_config(context, path));
            }
        }
        if let Some(git_bash) = find_git_bash_of_git_on_path(context) {
            return Ok(get_bash_shell_config(context, &git_bash));
        }
        if let Some(bash) = find_executable_on_path(context, "bash.exe") {
            return Ok(get_bash_shell_config(context, &bash));
        }
        let searched: Vec<String> = paths.iter().map(|path| format!("  {path}")).collect();
        return Err(ShellError(format!(
            "No bash shell found. Options:\n  1. Install Git for Windows: https://git-scm.com/download/win\n  2. Add your bash to PATH (Cygwin, MSYS2, etc.)\n  3. Set shellPath in settings.json\n\nSearched Git Bash in:\n{}\n  the Git for Windows installation of git.exe on PATH",
            searched.join("\n")
        )));
    }

    if context.probe.path_exists("/bin/bash") {
        return Ok(get_bash_shell_config(context, "/bin/bash"));
    }
    if let Some(bash) = find_executable_on_path(context, "bash") {
        return Ok(get_bash_shell_config(context, &bash));
    }
    Ok(ShellConfig {
        shell: "sh".into(),
        args: vec!["-c".into()],
        command_transport: None,
    })
}

/// Resolve PowerShell on Windows, preferring PowerShell 7 when available.
pub fn get_power_shell_config(context: &ShellContext<'_>) -> Result<ShellConfig, ShellError> {
    if !context.platform.is_windows() {
        return Err(ShellError(
            "The powershell tool is only available on Windows.".into(),
        ));
    }
    let mut shell = find_executable_on_path(context, "pwsh.exe");
    if shell.is_none()
        && let Some(program_files) = env_value(context, "ProgramFiles")
    {
        let pwsh7 = win32_path::join(&[&program_files, "PowerShell", "7", "pwsh.exe"]);
        if context.probe.path_exists(&pwsh7) {
            shell = Some(pwsh7);
        }
    }
    if shell.is_none() {
        shell = find_executable_on_path(context, "powershell.exe");
    }
    if shell.is_none()
        && let Some(system_root) = env_value(context, "SystemRoot")
    {
        let windows_power_shell = win32_path::join(&[
            &system_root,
            "System32",
            "WindowsPowerShell",
            "v1.0",
            "powershell.exe",
        ]);
        if context.probe.path_exists(&windows_power_shell) {
            shell = Some(windows_power_shell);
        }
    }
    let Some(shell) = shell else {
        return Err(ShellError(
            "No PowerShell executable found. Install PowerShell or add powershell.exe/pwsh.exe to PATH."
                .into(),
        ));
    };
    Ok(ShellConfig {
        shell,
        args: POWERSHELL_ARGS
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect(),
        command_transport: None,
    })
}

/// Environment entries to set on top of the inherited environment so tools in the bin directory are found.
pub fn get_shell_env(context: &ShellContext<'_>) -> io::Result<Vec<(String, String)>> {
    let bin_dir = get_bin_dir(context.environment)?
        .to_string_lossy()
        .into_owned();
    let delimiter = if context.platform.is_windows() {
        ';'
    } else {
        ':'
    };
    let (path_key, current_path) = ["PATH", "Path", "path"]
        .iter()
        .find_map(|key| {
            context
                .environment
                .env(key)
                .map(|value| ((*key).to_owned(), value))
        })
        .unwrap_or_else(|| ("PATH".to_owned(), String::new()));
    let has_bin_dir = current_path
        .split(delimiter)
        .filter(|entry| !entry.is_empty())
        .any(|entry| entry == bin_dir);
    let updated = if has_bin_dir {
        current_path
    } else {
        [bin_dir.as_str(), current_path.as_str()]
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(&delimiter.to_string())
    };
    Ok(vec![(path_key, updated)])
}

/// Sanitize binary output for display/storage.
///
/// Removes control characters (except tab, newline, carriage return) and the Unicode interlinear
/// annotation characters U+FFF9..U+FFFB.
pub fn sanitize_binary_output(text: &str) -> String {
    text.chars()
        .filter(|ch| {
            !matches!(
                ch,
                '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fff9}'..='\u{fffb}'
            )
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillSignal {
    Stop,
    Terminate,
    Kill,
}

/// Process signalling used to stop shells, replaceable for tests.
pub trait ProcessControl: Send + Sync {
    fn signal_group(&self, pid: u32, signal: KillSignal) -> io::Result<()>;
    fn signal_process(&self, pid: u32, signal: KillSignal) -> io::Result<()>;
    /// Start `taskkill` detached, without waiting for it.
    fn spawn_taskkill(&self, taskkill: &str, args: &[String]) -> io::Result<()>;
    /// Run `taskkill` and wait for it, at most `timeout`.
    fn run_taskkill(&self, taskkill: &str, args: &[String], timeout: Duration) -> io::Result<()>;
}

pub struct SystemProcessControl;

#[cfg(unix)]
fn send_signal(target: i32, signal: KillSignal) -> io::Result<()> {
    let signal = match signal {
        KillSignal::Stop => libc::SIGSTOP,
        KillSignal::Terminate => libc::SIGTERM,
        KillSignal::Kill => libc::SIGKILL,
    };
    // SAFETY: kill(2) takes plain integers and has no memory preconditions.
    if unsafe { libc::kill(target, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn signalable_pid(pid: u32) -> io::Result<i32> {
    match i32::try_from(pid) {
        Ok(pid) if pid > 1 => Ok(pid),
        _ => Err(io::Error::from(io::ErrorKind::InvalidInput)),
    }
}

impl ProcessControl for SystemProcessControl {
    #[cfg(unix)]
    fn signal_group(&self, pid: u32, signal: KillSignal) -> io::Result<()> {
        let pid = signalable_pid(pid)?;
        send_signal(-pid, signal)
    }

    #[cfg(not(unix))]
    fn signal_group(&self, _pid: u32, _signal: KillSignal) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    #[cfg(unix)]
    fn signal_process(&self, pid: u32, signal: KillSignal) -> io::Result<()> {
        let pid = signalable_pid(pid)?;
        send_signal(pid, signal)
    }

    #[cfg(not(unix))]
    fn signal_process(&self, _pid: u32, _signal: KillSignal) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    fn spawn_taskkill(&self, taskkill: &str, args: &[String]) -> io::Result<()> {
        Command::new(taskkill)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
    }

    fn run_taskkill(&self, taskkill: &str, args: &[String], timeout: Duration) -> io::Result<()> {
        let mut child = Command::new(taskkill)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let started = std::time::Instant::now();
        while child.try_wait()?.is_none() {
            if started.elapsed() >= timeout {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

/// Detached child processes of one session, tracked so they can be killed on shutdown signals.
#[derive(Default)]
pub struct DetachedChildTracker {
    pids: Mutex<Vec<u32>>,
}

impl DetachedChildTracker {
    pub fn track(&self, pid: u32) {
        let mut pids = self
            .pids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !pids.contains(&pid) {
            pids.push(pid);
        }
    }

    pub fn untrack(&self, pid: u32) {
        self.pids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|tracked| *tracked != pid);
    }

    /// Kill every tracked shell process tree. On Windows this blocks until taskkill finishes.
    pub fn kill_all(
        &self,
        platform: HostPlatform,
        environment: &SessionEnvironment,
        control: &dyn ProcessControl,
    ) {
        let pids: Vec<u32> = std::mem::take(
            &mut *self
                .pids
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        if pids.is_empty() {
            return;
        }
        if platform.is_windows() {
            let mut args = vec!["/F".to_owned(), "/T".to_owned()];
            for pid in &pids {
                args.push("/PID".into());
                args.push(pid.to_string());
            }
            let _ = control.run_taskkill(
                &get_taskkill_path(environment),
                &args,
                Duration::from_millis(2000),
            );
        } else {
            for pid in pids {
                kill_process_tree(pid, platform, environment, control);
            }
        }
    }
}

/// The trusted System32 executable, so cleanup does not depend on PATH.
fn get_taskkill_path(environment: &SessionEnvironment) -> String {
    let root = environment
        .env("SystemRoot")
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| "C:\\Windows".to_owned());
    win32_path::join(&[&root, "System32", "taskkill.exe"])
}

/// Kill a process and all its children.
pub fn kill_process_tree(
    pid: u32,
    platform: HostPlatform,
    environment: &SessionEnvironment,
    control: &dyn ProcessControl,
) {
    if platform.is_windows() {
        let args = vec![
            "/F".to_owned(),
            "/T".to_owned(),
            "/PID".to_owned(),
            pid.to_string(),
        ];
        let _ = control.spawn_taskkill(&get_taskkill_path(environment), &args);
        return;
    }
    if platform == HostPlatform::Darwin {
        let _ = control.signal_group(pid, KillSignal::Stop);
    }
    if control.signal_group(pid, KillSignal::Kill).is_err() {
        let _ = control.signal_process(pid, KillSignal::Kill);
    }
}
