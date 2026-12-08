use std::{path::Path, process::Command};

use pixy_core::utils::{
    platform::HostPlatform,
    shell::{CommandTransport, SHELL_COMMAND_ENV_VAR, ShellConfig, ShellContext, get_shell_config},
};

use super::shell_support::{FakeProbe, environment, found, not_found};

fn windows_config(
    variables: &[(&str, &str)],
    probe: &FakeProbe,
    shell: Option<&str>,
) -> ShellConfig {
    let env = environment(variables);
    get_shell_config(
        &ShellContext {
            platform: HostPlatform::Win32,
            environment: &env,
            probe,
        },
        shell,
    )
    .unwrap()
}

#[test]
fn resolves_legacy_wsl_bash_detection() {
    let cases: [(Option<&str>, &str, bool); 6] = [
        (Some("D:\\WinNT\\"), "d:/WINNT/System32/BASH.EXE", true),
        (Some("D:\\WinNT"), "D:\\WinNT\\Sysnative\\bash.exe", true),
        (None, "E:\\Windows\\System32\\bash.exe", true),
        (Some("D:\\WinNT"), "D:\\Git\\bin\\bash.exe", false),
        (Some("D:\\WinNT"), "E:\\Windows\\System32\\bash.exe", false),
        (Some("WinNT"), "C:\\Windows\\System32\\bash.exe", false),
    ];
    for (system_root, shell, legacy_wsl) in cases {
        let variables: Vec<(&str, &str)> = system_root
            .map(|root| ("SystemRoot", root))
            .into_iter()
            .collect();
        let config = windows_config(&variables, &FakeProbe::everything_exists(), Some(shell));
        let expected = if legacy_wsl {
            CommandTransport::Stdin
        } else {
            CommandTransport::Env
        };
        assert_eq!(
            config.command_transport,
            Some(expected),
            "{system_root:?} {shell}"
        );
    }
}

#[test]
fn resolves_windows_bash_command_transport() {
    let cases: [(&str, Option<CommandTransport>); 6] = [
        (
            "C:\\Program Files\\Git\\bin\\bash.exe",
            Some(CommandTransport::Env),
        ),
        ("C:\\msys64\\usr\\bin\\bash", Some(CommandTransport::Env)),
        (
            "C:\\Users\\me\\AppData\\Local\\Microsoft\\WindowsApps\\bash.exe",
            None,
        ),
        (
            "C:\\Users\\me\\AppData\\Local\\Microsoft\\WindowsApps\\CanonicalGroupLimited.Ubuntu_79rhkp1fndgsc\\bash.exe",
            None,
        ),
        ("C:\\Program Files\\Git\\usr\\bin\\dash.exe", None),
        ("C:\\Program Files\\PowerShell\\7\\pwsh.exe", None),
    ];
    for (shell, transport) in cases {
        let config = windows_config(&[], &FakeProbe::everything_exists(), Some(shell));
        assert_eq!(config.command_transport, transport, "{shell}");
    }
}

#[test]
fn keeps_argv_transport_off_windows() {
    let probe = FakeProbe::everything_exists();
    let env = environment(&[]);
    let config = get_shell_config(
        &ShellContext {
            platform: HostPlatform::Linux,
            environment: &env,
            probe: &probe,
        },
        Some("/usr/bin/bash"),
    )
    .unwrap();
    assert_eq!(
        config,
        ShellConfig {
            shell: "/usr/bin/bash".into(),
            args: vec!["-c".into()],
            command_transport: None
        }
    );
}

const HOST_BASH: &str = "/bin/bash";

fn run_command(command: &str, config: &ShellConfig) -> (Option<i32>, String) {
    let mut process = Command::new(&config.shell);
    process
        .args(&config.args)
        .current_dir(tempfile::env::temp_dir());
    match config.command_transport {
        Some(CommandTransport::Env) => {
            process.env(SHELL_COMMAND_ENV_VAR, command);
        }
        Some(CommandTransport::Stdin) => {}
        _ => {
            process.arg(command);
        }
    }
    let output = process.stdin(std::process::Stdio::null()).output().unwrap();
    let mut text = output.stdout;
    text.extend_from_slice(&output.stderr);
    (
        output.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

fn host_config() -> ShellConfig {
    windows_config(&[], &FakeProbe::everything_exists(), Some(HOST_BASH))
}

#[test]
fn runs_commands_longer_than_the_argv_truncation_limit_in_full() {
    if !Path::new(HOST_BASH).exists() {
        return;
    }
    let command = format!(
        "printf 'START\\n'; # {}\nprintf 'DONE\\n'",
        "a ".repeat(10_000)
    );
    assert_eq!(
        run_command(&command, &host_config()),
        (Some(0), "START\nDONE\n".into())
    );
}

#[test]
fn runs_newline_separated_commands_without_spaces_in_full() {
    if !Path::new(HOST_BASH).exists() {
        return;
    }
    assert_eq!(
        run_command("true\nfalse", &host_config()),
        (Some(1), String::new())
    );
}

#[test]
fn runs_commands_that_start_with_a_dash_as_commands() {
    if !Path::new(HOST_BASH).exists() {
        return;
    }
    let (code, output) = run_command("--", &host_config());
    assert_eq!(code, Some(127));
    assert!(output.contains("--: command not found"), "{output}");
}

#[test]
fn keeps_argv_command_semantics_for_status_stdin_and_exit() {
    if !Path::new(HOST_BASH).exists() {
        return;
    }
    let command = "printf 'status=%s\\n' \"$?\"; [ -c /dev/stdin ] && echo stdin=device\nexit 7";
    assert_eq!(
        run_command(command, &host_config()),
        (Some(7), "status=0\nstdin=device\n".into())
    );
}

#[test]
fn hides_the_command_variable_from_the_command_and_its_children() {
    if !Path::new(HOST_BASH).exists() {
        return;
    }
    let command = format!(
        "printf '%s\\n' \"${{{SHELL_COMMAND_ENV_VAR}-unset}}\"; env | grep -c {SHELL_COMMAND_ENV_VAR}"
    );
    assert_eq!(
        run_command(&command, &host_config()),
        (Some(1), "unset\n0\n".into())
    );
}

#[test]
fn fails_when_a_caller_appends_the_command_to_args_instead() {
    if !Path::new(HOST_BASH).exists() {
        return;
    }
    let config = ShellConfig {
        command_transport: Some(CommandTransport::Argv),
        ..host_config()
    };
    assert_ne!(run_command("echo appended", &config).0, Some(0));
}

const GIT: &str = "G:\\Programmi Aggiuntivi\\Git\\cmd\\git.exe";
const GIT_BASH: &str = "G:\\Programmi Aggiuntivi\\Git\\bin\\bash.exe";
const WSL_BASH: &str = "C:\\Windows\\System32\\bash.exe";

fn discovery_env() -> pixy_core::core::session_environment::SessionEnvironment {
    environment(&[
        ("ProgramFiles", "C:\\Program Files"),
        ("ProgramFiles(x86)", "C:\\Program Files (x86)"),
        ("SystemRoot", "C:\\Windows"),
    ])
}

fn on_path(git_shell_path: Option<&'static str>, installed: &[&str]) -> FakeProbe {
    FakeProbe::only(installed).with_runs(move |command, args| {
        if command == "where" {
            return match args[0] {
                "git.exe" => found(&format!("{GIT}\r\n")),
                "bash.exe" => found(&format!("{WSL_BASH}\r\n")),
                _ => not_found(),
            };
        }
        if command == GIT && args == ["var", "GIT_SHELL_PATH"] {
            return match git_shell_path {
                Some(path) => found(&format!("{path}\n")),
                None => not_found(),
            };
        }
        panic!("unexpected spawn: {command} {args:?}");
    })
}

#[test]
fn prefers_git_bash_of_git_on_path_over_the_wsl_launcher_on_path() {
    let probe = on_path(
        Some("G:/Programmi Aggiuntivi/Git/usr/bin/sh.exe"),
        &[GIT, GIT_BASH, WSL_BASH],
    );
    let env = discovery_env();
    let config = get_shell_config(
        &ShellContext {
            platform: HostPlatform::Win32,
            environment: &env,
            probe: &probe,
        },
        None,
    )
    .unwrap();
    assert_eq!(
        (config.shell.as_str(), config.command_transport),
        (GIT_BASH, Some(CommandTransport::Env))
    );
}

#[test]
fn keeps_git_bash_under_program_files_first_without_running_git() {
    let program_files_bash = "C:\\Program Files\\Git\\bin\\bash.exe";
    let probe = on_path(
        Some("G:/Programmi Aggiuntivi/Git/usr/bin/sh.exe"),
        &[program_files_bash, GIT, GIT_BASH],
    );
    let env = discovery_env();
    let config = get_shell_config(
        &ShellContext {
            platform: HostPlatform::Win32,
            environment: &env,
            probe: &probe,
        },
        None,
    )
    .unwrap();
    assert_eq!(
        (config.shell.as_str(), config.command_transport),
        (program_files_bash, Some(CommandTransport::Env))
    );
    assert!(probe.runs.lock().unwrap().is_empty());
}

#[test]
fn shell_mode_selects_powershell_when_the_only_bash_is_wsl() {
    use pixy_core::core::{settings_manager::shell_mode_tool, tools::ToolName};

    for git_shell_path in [None, Some("G:/Tools/sh.exe")] {
        let probe = on_path(git_shell_path, &[GIT, WSL_BASH]);
        let env = discovery_env();
        let context = ShellContext {
            platform: HostPlatform::Win32,
            environment: &env,
            probe: &probe,
        };
        assert_eq!(shell_mode_tool(&context, None), ToolName::Powershell);
        assert_eq!(shell_mode_tool(&context, Some(WSL_BASH)), ToolName::Bash);
    }
}

#[test]
fn searches_past_the_wsl_launcher_for_bash_on_path() {
    let probe = FakeProbe::only(&[WSL_BASH, GIT_BASH]).with_runs(|command, args| {
        assert_eq!(command, "where");
        match args[0] {
            "git.exe" => not_found(),
            "bash.exe" => found(&format!("{WSL_BASH}\r\n{GIT_BASH}\r\n")),
            _ => panic!("unexpected lookup: {args:?}"),
        }
    });
    assert_eq!(
        windows_config(&[("SystemRoot", "C:\\Windows")], &probe, None).shell,
        GIT_BASH
    );
}
