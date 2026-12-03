use pixy_core::{
    core::tools::powershell::{WINDOWS_POWERSHELL_EXIT_SUFFIX, power_shell_command},
    utils::shell::POWERSHELL_ARGS,
};

#[test]
fn uses_process_local_execution_policy_bypass() {
    assert_eq!(
        POWERSHELL_ARGS,
        [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command"
        ]
    );
}

#[test]
fn adds_the_exit_suffix_only_for_windows_powershell() {
    let prefix = "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}\n";
    assert_eq!(
        power_shell_command(
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\POWERSHELL.EXE",
            "dir"
        ),
        format!("{prefix}dir{WINDOWS_POWERSHELL_EXIT_SUFFIX}")
    );
    assert_eq!(
        power_shell_command("C:\\Program Files\\PowerShell\\7\\pwsh.exe", "dir"),
        format!("{prefix}dir")
    );
}

#[test]
fn leaves_a_command_ending_in_a_backtick_unchanged() {
    let prefix = "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}\n";
    assert_eq!(
        power_shell_command("powershell.exe", "Write-Output done `"),
        format!("{prefix}Write-Output done `")
    );
}

#[cfg(windows)]
mod windows {
    use std::sync::{Arc, Mutex};

    use pixy_core::{
        core::{
            session_environment::SessionEnvironment,
            tools::{
                bash::{BashOperations, ExecOptions},
                powershell::LocalPowerShellOperations,
            },
        },
        utils::shell::POWERSHELL_ARGS,
    };

    fn environment() -> SessionEnvironment {
        SessionEnvironment::new(
            tempfile::env::temp_dir(),
            tempfile::env::temp_dir(),
            |name| match name {
                "SystemRoot" => Some("C:\\Windows".to_owned()),
                "ProgramFiles" => Some("C:\\Program Files".to_owned()),
                "PATH" => Some(
                    "C:\\Windows\\System32\\WindowsPowerShell\\v1.0;C:\\Windows\\System32"
                        .to_owned(),
                ),
                _ => None,
            },
        )
    }

    #[tokio::test]
    async fn executes_powershell_commands_with_utf8_output() {
        let operations = LocalPowerShellOperations::new(environment());
        let chunks = Arc::new(Mutex::new(Vec::new()));
        let sink = chunks.clone();
        let result = operations
            .exec(
                "Write-Output 'h\u{e9}llo \u{20ac}'; Get-ExecutionPolicy -Scope Process".into(),
                tempfile::env::temp_dir(),
                ExecOptions {
                    on_data: Arc::new(move |data| sink.lock().unwrap().extend_from_slice(data)),
                    data_gate: None,
                    signal: None,
                    timeout: None,
                    env: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        let output = String::from_utf8_lossy(&chunks.lock().unwrap()).into_owned();
        assert!(output.contains("h\u{e9}llo \u{20ac}"));
        assert!(output.contains("Bypass"));
        assert_eq!(POWERSHELL_ARGS.len(), 5);
    }
}
