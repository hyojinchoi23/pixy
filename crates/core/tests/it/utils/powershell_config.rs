use pixy_core::utils::{
    platform::HostPlatform,
    shell::{POWERSHELL_ARGS, ProbeOutput, ShellConfig, ShellContext, get_power_shell_config},
};

use super::shell_support::{FakeProbe, environment, found, not_found};

const PWSH7: &str = "D:\\Applications\\PowerShell\\7\\pwsh.exe";
const WINDOWS_POWER_SHELL: &str = "E:\\WinNT\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";

fn config(shell: &str) -> ShellConfig {
    ShellConfig {
        shell: shell.to_owned(),
        args: POWERSHELL_ARGS
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect(),
        command_transport: None,
    }
}

fn resolve(probe: &FakeProbe) -> Result<ShellConfig, pixy_core::utils::shell::ShellError> {
    let env = environment(&[
        ("ProgramFiles", "D:\\Applications"),
        ("SystemRoot", "E:\\WinNT"),
    ]);
    get_power_shell_config(&ShellContext {
        platform: HostPlatform::Win32,
        environment: &env,
        probe,
    })
}

#[test]
fn prefers_powershell_7_on_path_over_known_installation_locations() {
    let shell = "E:\\Tools\\pwsh.exe";
    let probe =
        FakeProbe::everything_exists().with_runs(move |_, _| found(&format!("{shell}\r\n")));
    assert_eq!(resolve(&probe).unwrap(), config(shell));
}

#[test]
fn finds_powershell_7_under_program_files_before_windows_powershell_on_path() {
    let probe = FakeProbe::only(&[PWSH7, WINDOWS_POWER_SHELL]).with_runs(|_, args| {
        if args[0] == "powershell.exe" {
            found(WINDOWS_POWER_SHELL)
        } else {
            not_found()
        }
    });
    assert_eq!(resolve(&probe).unwrap(), config(PWSH7));
}

#[test]
fn prefers_windows_powershell_on_path_over_its_system_installation() {
    let shell = "E:\\Tools\\powershell.exe";
    let probe = FakeProbe::only(&[shell, WINDOWS_POWER_SHELL]).with_runs(move |_, args| {
        if args[0] == "powershell.exe" {
            found(shell)
        } else {
            not_found()
        }
    });
    assert_eq!(resolve(&probe).unwrap(), config(shell));
}

#[test]
fn finds_windows_powershell_under_system_root_when_path_lookup_is_unavailable() {
    let probe = FakeProbe::only(&[WINDOWS_POWER_SHELL]).with_runs(|_, _| ProbeOutput {
        status: None,
        stdout: None,
    });
    assert_eq!(resolve(&probe).unwrap(), config(WINDOWS_POWER_SHELL));
}

#[test]
fn reports_an_error_when_no_powershell_installation_exists() {
    let probe = FakeProbe::only(&[]);
    let error = resolve(&probe).unwrap_err();
    assert!(error.0.contains("No PowerShell executable found"));
}
