#[cfg(windows)]
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};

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

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        },
    },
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
            if executable == "bash.exe" {
                return stdout
                    .lines()
                    .map(super::text::trim_js)
                    .find(|path| {
                        !path.is_empty()
                            && !is_legacy_wsl_bash_path(context, path)
                            && context.probe.path_exists(path)
                    })
                    .map(str::to_owned);
            }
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

#[cfg(windows)]
pub(crate) fn oem_output_encoding() -> Option<&'static encoding_rs::Encoding> {
    use windows_sys::Win32::Globalization::GetOEMCP;

    // SAFETY: GetOEMCP takes no arguments and has no caller preconditions.
    let code_page = unsafe { GetOEMCP() };
    match code_page {
        866 => Some(encoding_rs::IBM866),
        874 => Some(encoding_rs::WINDOWS_874),
        932 => Some(encoding_rs::SHIFT_JIS),
        936 => Some(encoding_rs::GBK),
        949 => Some(encoding_rs::EUC_KR),
        950 => Some(encoding_rs::BIG5),
        _ => None,
    }
}

#[cfg(not(windows))]
pub(crate) fn oem_output_encoding() -> Option<&'static encoding_rs::Encoding> {
    None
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
    Probe,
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
        KillSignal::Probe => 0,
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
        let mut tracked = self
            .pids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pids = std::mem::take(&mut *tracked);
        if pids.is_empty() {
            return;
        }
        if platform.is_windows() {
            drop(tracked);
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
            drop(tracked);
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
    let _ = control.signal_group(pid, KillSignal::Kill);
}

#[cfg(unix)]
pub(crate) async fn wait_for_unreaped_child(pid: u32) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut exits = signal(SignalKind::child())?;
    loop {
        match child_has_exited(pid) {
            Ok(true) => return Ok(()),
            Ok(false) => {
                exits.recv().await;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn child_has_exited(pid: u32) -> io::Result<bool> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    // SAFETY: waitid(2) writes one siginfo_t into `info`, read only after it succeeds.
    unsafe {
        let result = libc::waitid(
            libc::P_PID,
            pid,
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        );
        if result == 0 {
            Ok(info.assume_init().si_pid() != 0)
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(unix)]
pub(crate) async fn wait_for_shell_group(pid: u32) -> io::Result<()> {
    wait_for_group_members(
        Duration::from_millis(100),
        ShellGroupProbe::new(pid),
        ShellGroupProbe::probe,
    )
    .await
}

#[cfg(unix)]
async fn wait_for_group_members<S, F>(
    interval: Duration,
    mut state: S,
    mut probe: impl FnMut(S) -> F,
) -> io::Result<()>
where
    F: Future<Output = io::Result<(S, bool)>>,
{
    let mut previously_empty = false;
    loop {
        let (next, empty) = probe(state).await?;
        if empty && previously_empty {
            return Ok(());
        }
        state = next;
        previously_empty = empty;
        if !empty {
            tokio::time::sleep(interval).await;
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test(start_paused = true)]
async fn shell_group_wait_confirms_a_transient_empty_count() {
    let mut counts = [0, 1, 0, 0].into_iter();
    wait_for_group_members(Duration::from_millis(100), (), |()| {
        std::future::ready(Ok(((), counts.next().unwrap() == 0)))
    })
    .await
    .unwrap();
    assert_eq!(counts.next(), None);
}

#[cfg(unix)]
pub(crate) async fn stop_shell_leftovers(pid: u32, control: &dyn ProcessControl) -> Option<usize> {
    let deadline = tokio::time::Instant::now() + super::child_process::EXIT_STDIO_GRACE;
    let waited = tokio::time::timeout_at(
        deadline,
        wait_for_group_members(
            Duration::from_millis(5),
            ShellGroupProbe::new(pid),
            ShellGroupProbe::probe,
        ),
    )
    .await;
    if let Ok(Err(_)) = waited {
        tokio::time::sleep_until(deadline).await;
    }
    let _ = control.signal_group(pid, KillSignal::Stop);
    let count = query_shell_group(pid).await.ok();
    if control.signal_group(pid, KillSignal::Kill).is_err() {
        return Some(0);
    }
    count
}

#[cfg(unix)]
struct ShellGroupProbe {
    pid: u32,
    #[cfg(target_os = "linux")]
    live_member: Option<u32>,
}

#[cfg(unix)]
impl ShellGroupProbe {
    fn new(pid: u32) -> Self {
        Self {
            pid,
            #[cfg(target_os = "linux")]
            live_member: None,
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn probe(self) -> io::Result<(Self, bool)> {
        let empty = query_shell_group(self.pid).await? == 0;
        Ok((self, empty))
    }

    #[cfg(target_os = "linux")]
    async fn probe(mut self) -> io::Result<(Self, bool)> {
        let pid = self.pid;
        let live_member = self.live_member;
        self.live_member = tokio::task::spawn_blocking(move || {
            let proc_dir = Path::new("/proc");
            linux_live_group_member(proc_dir, pid, live_member, || {
                linux_shell_group_members(proc_dir, pid)?.next().transpose()
            })
        })
        .await??;
        let empty = self.live_member.is_none();
        Ok((self, empty))
    }
}

#[cfg(unix)]
async fn query_shell_group(pid: u32) -> io::Result<usize> {
    tokio::task::spawn_blocking(move || shell_group_members(pid)).await?
}

#[cfg(target_os = "macos")]
fn shell_group_members(pid: u32) -> io::Result<usize> {
    let group = signalable_pid(pid)?;
    let mut pids = vec![0; 32];
    loop {
        let size =
            i32::try_from(pids.len() * size_of::<libc::pid_t>()).map_err(io::Error::other)?;
        // SAFETY: the pointer and `size` describe the same live `pids` buffer.
        let count = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), size) };
        let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
        if count < pids.len() {
            pids.truncate(count);
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }
    Ok(pids
        .into_iter()
        .filter(|&member| {
            if member == group {
                return false;
            }
            let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
            let size = size_of::<libc::proc_bsdinfo>() as i32;
            // SAFETY: `info` holds `size` bytes and is read only after a full write.
            unsafe {
                let read = libc::proc_pidinfo(
                    member,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    size,
                );
                if read != size {
                    return false;
                }
                let info = info.assume_init();
                info.pbi_pgid == pid && info.pbi_status != libc::SZOMB
            }
        })
        .count())
}

#[cfg(target_os = "linux")]
fn shell_group_members(pid: u32) -> io::Result<usize> {
    linux_shell_group_members(Path::new("/proc"), pid)?
        .try_fold(0, |count, member| member.map(|_| count + 1))
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_shell_group_members(
    proc_dir: &Path,
    pid: u32,
) -> io::Result<impl Iterator<Item = io::Result<u32>> + '_> {
    Ok(std::fs::read_dir(proc_dir)?.filter_map(move |entry| {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return Some(Err(error)),
        };
        let name = entry.file_name();
        let member = name.to_str()?.parse::<u32>().ok()?;
        if member == pid {
            return None;
        }
        match linux_process_is_live_group_member(&entry.path().join("stat"), pid) {
            Ok(true) => Some(Ok(member)),
            Ok(false) => None,
            Err(error) => Some(Err(error)),
        }
    }))
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_process_is_live_group_member(stat: &Path, group: u32) -> io::Result<bool> {
    let stat = match std::fs::read(stat) {
        Ok(stat) => stat,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let Some(comm_end) = stat.iter().rposition(|&byte| byte == b')') else {
        return Ok(false);
    };
    let mut fields = stat[comm_end + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty());
    Ok(
        matches!(fields.next(), Some(state) if state != b"Z" && state != b"X")
            && fields.nth(1) == Some(group.to_string().as_bytes()),
    )
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_live_group_member(
    proc_dir: &Path,
    group: u32,
    known: Option<u32>,
    discover: impl FnOnce() -> io::Result<Option<u32>>,
) -> io::Result<Option<u32>> {
    if let Some(member) = known
        && linux_process_is_live_group_member(
            &proc_dir.join(member.to_string()).join("stat"),
            group,
        )?
    {
        return Ok(Some(member));
    }
    discover()
}

#[cfg(all(test, unix))]
#[test]
fn linux_live_group_poll_reads_only_the_known_member() {
    let dir = tempfile::tempdir().unwrap();
    let proc_dir = dir.path();
    for (pid, stat) in [
        (42, "42 (leader) Z 1 42"),
        (43, "43 (sleep) S 1 42"),
        (44, "44 (other) S 1 44"),
    ] {
        let path = proc_dir.join(pid.to_string());
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("stat"), stat).unwrap();
    }
    let discover = || linux_shell_group_members(proc_dir, 42)?.next().transpose();
    let found = linux_live_group_member(proc_dir, 42, None, discover).unwrap();
    assert_eq!(found, Some(43));
    assert_eq!(
        linux_live_group_member(proc_dir, 42, found, || Err(
            io::ErrorKind::PermissionDenied.into()
        ))
        .unwrap(),
        found
    );

    std::fs::write(proc_dir.join("43/stat"), "43 (sleep) Z 1 42").unwrap();
    std::fs::write(proc_dir.join("44/stat"), "44 (successor) S 1 42").unwrap();
    assert_eq!(
        linux_live_group_member(proc_dir, 42, found, discover).unwrap(),
        Some(44)
    );
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn shell_group_members(_pid: u32) -> io::Result<usize> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
pub(crate) struct ShellJob(OwnedHandle);

#[cfg(windows)]
impl ShellJob {
    pub(crate) fn spawn(
        command: &mut tokio::process::Command,
    ) -> io::Result<(tokio::process::Child, Self)> {
        let job = Self::new()?;
        let mut child = command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true)
            .spawn()?;
        if let Err(error) = job.assign_and_resume(&child) {
            let _ = child.start_kill();
            return Err(error);
        }
        Ok((child, job))
    }

    fn assign_and_resume(&self, child: &tokio::process::Child) -> io::Result<()> {
        let (process, pid) = child
            .raw_handle()
            .zip(child.id())
            .ok_or_else(|| io::Error::other("Shell process handle is unavailable"))?;
        // SAFETY: The job and child own these handles for the duration of the call.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        for thread in open_shell_threads(pid)? {
            // SAFETY: The owned thread handle is live and was opened with THREAD_SUSPEND_RESUME.
            match unsafe { ResumeThread(thread.as_raw_handle()) } {
                0 | 1 => (),
                u32::MAX => return Err(io::Error::last_os_error()),
                _ => return Err(io::Error::other("Shell thread remains suspended")),
            }
        }
        Ok(())
    }

    fn new() -> io::Result<Self> {
        // SAFETY: Null pointers request an unnamed job with a non-inheritable handle.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a new handle owned by this caller.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        job.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
        Ok(job)
    }

    pub(crate) fn preserve_leftovers(self) -> io::Result<()> {
        self.set_limits(JOB_OBJECT_LIMIT_BREAKAWAY_OK)
    }

    fn set_limits(&self, flags: u32) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: The job handle is live and the buffer matches the information class.
        let ok = unsafe {
            SetInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn active_processes(&self) -> io::Result<usize> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: The job handle is live and the writable buffer matches the information class.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut accounting).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let active = accounting.ActiveProcesses as usize;
        if active == 0 {
            return Ok(0);
        }
        let ids = self.process_ids()?;
        let hosts = console_host_ids()?;
        let console_hosts = ids.iter().filter(|id| hosts.contains(id)).count();
        Ok(active.saturating_sub(console_hosts))
    }

    fn process_ids(&self) -> io::Result<Vec<usize>> {
        const HEADER: usize = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
            .div_ceil(size_of::<usize>());
        let mut capacity = 16;
        loop {
            let mut buffer = vec![0usize; HEADER + capacity];
            let bytes =
                u32::try_from(buffer.len() * size_of::<usize>()).map_err(io::Error::other)?;
            // SAFETY: The job handle is live and `buffer` is a writable, aligned block of `bytes`.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    bytes,
                    null_mut(),
                )
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                    return Err(error);
                }
            }
            // SAFETY: The buffer starts with a JOBOBJECT_BASIC_PROCESS_ID_LIST header the call filled.
            let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
            let assigned = list.NumberOfAssignedProcesses as usize;
            let listed = list.NumberOfProcessIdsInList as usize;
            if ok != 0 && listed >= assigned {
                return Ok(buffer[HEADER..HEADER + listed.min(capacity)].to_vec());
            }
            capacity = assigned.max(capacity * 2);
        }
    }

    fn terminate(&self) -> io::Result<()> {
        // SAFETY: The job handle is live and the exit code is passed by value.
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
fn console_host_ids() -> io::Result<Vec<usize>> {
    const ENTRY_SIZE: u32 = size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: TH32CS_SNAPPROCESS requests a system-wide process snapshot and ignores the PID.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful snapshot call returned a new handle owned by this caller.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: ENTRY_SIZE,
        ..Default::default()
    };
    // SAFETY: The snapshot is live and entry is writable with its size initialized.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut hosts = Vec::new();
    loop {
        let name = &entry.szExeFile;
        let name = String::from_utf16_lossy(
            &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())],
        );
        if name.eq_ignore_ascii_case("conhost.exe") {
            hosts.push(entry.th32ProcessID as usize);
        }
        entry.dwSize = ENTRY_SIZE;
        // SAFETY: The snapshot is live and entry is writable with its size initialized.
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                return Err(error);
            }
            return Ok(hosts);
        }
    }
}

#[cfg(windows)]
fn open_shell_threads(pid: u32) -> io::Result<Vec<OwnedHandle>> {
    const ENTRY_SIZE: u32 = size_of::<THREADENTRY32>() as u32;
    const OWNER_PID_END: u32 =
        (std::mem::offset_of!(THREADENTRY32, th32OwnerProcessID) + size_of::<u32>()) as u32;

    // SAFETY: TH32CS_SNAPTHREAD requests a system-wide thread snapshot and ignores the PID.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful snapshot call returned a new handle owned by this caller.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = THREADENTRY32 {
        dwSize: ENTRY_SIZE,
        ..Default::default()
    };
    // SAFETY: The snapshot is live and entry is writable with its size initialized.
    if unsafe { Thread32First(snapshot.as_raw_handle(), &raw mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }

    let mut threads = Vec::new();
    loop {
        if entry.dwSize >= OWNER_PID_END && entry.th32OwnerProcessID == pid {
            // SAFETY: The thread ID is passed by value and the handle will not be inherited.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OpenThread returned a new handle owned by this caller.
            threads.push(unsafe { OwnedHandle::from_raw_handle(thread) });
        }
        entry.dwSize = ENTRY_SIZE;
        // SAFETY: The snapshot is live and entry is writable with its size initialized.
        if unsafe { Thread32Next(snapshot.as_raw_handle(), &raw mut entry) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                return Err(error);
            }
            break;
        }
    }
    if threads.is_empty() {
        return Err(io::Error::other("Shell thread was not found"));
    }
    Ok(threads)
}

#[cfg(windows)]
pub(crate) fn stop_shell_leftovers(job: &ShellJob) -> Option<usize> {
    let active = job.active_processes().ok()?;
    if active > 0 {
        job.terminate().ok()?;
    }
    Some(active)
}

#[cfg(all(test, windows))]
mod job_tests {
    use super::*;

    #[tokio::test]
    async fn shell_job_contains_the_child_started_at_shell_startup() {
        let mut command = tokio::process::Command::new("cmd.exe");
        command.args([
            "/D",
            "/C",
            "start",
            "/B",
            "ping.exe",
            "-n",
            "3",
            "127.0.0.1",
        ]);
        let (mut child, job) = ShellJob::spawn(&mut command).unwrap();
        assert!(child.wait().await.unwrap().success());
        assert_eq!(job.active_processes().unwrap(), 1);
    }

    #[tokio::test]
    async fn shell_job_permits_explicit_breakaway() {
        use std::os::windows::process::CommandExt;
        use tokio::io::AsyncWriteExt;
        use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;

        const PROBE: &str = "pixy-breakaway-child-probe";
        const STARTED: &str = "breakaway process started";
        if std::env::args().any(|argument| argument == PROBE) {
            let mut ready = String::new();
            std::io::stdin().read_line(&mut ready).unwrap();
            assert_eq!(ready, "go\n");
            let status = Command::new("cmd.exe")
                .args(["/D", "/C", "exit", "0"])
                .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
                .status()
                .unwrap();
            assert!(status.success());
            println!("{STARTED}");
            return;
        }

        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        let (_, module) = module_path!().split_once("::").unwrap();
        command
            .args([
                "--exact",
                &format!("{module}::shell_job_permits_explicit_breakaway"),
                "--nocapture",
                "--skip",
                PROBE,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, _job) = ShellJob::spawn(&mut command).unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"go\n")
            .await
            .unwrap();
        let output = child.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains(STARTED));
    }
}
