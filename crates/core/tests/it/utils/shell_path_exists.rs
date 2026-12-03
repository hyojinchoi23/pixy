use pixy_core::utils::{
    platform::HostPlatform,
    shell::{ShellContext, get_power_shell_config, get_shell_config},
};

use super::shell_support::{FakeProbe, environment, found, not_found};

const ALIASES_DIR: &str = "D:\\Users\\test\\AppData\\Local\\Microsoft\\WindowsApps";

fn windows_context<'a>(
    environment: &'a pixy_core::core::session_environment::SessionEnvironment,
    probe: &'a FakeProbe,
) -> ShellContext<'a> {
    ShellContext {
        platform: HostPlatform::Win32,
        environment,
        probe,
    }
}

#[test]
fn accepts_bash_exe_and_pwsh_exe_found_on_path() {
    for executable in ["bash.exe", "pwsh.exe"] {
        let alias = format!("{ALIASES_DIR}\\{executable}");
        let returned = alias.clone();
        let probe =
            FakeProbe::everything_exists().with_runs(move |_, _| found(&format!("{returned}\r\n")));
        let env = environment(&[]);
        let context = windows_context(&env, &probe);
        let config = if executable == "pwsh.exe" {
            get_power_shell_config(&context).unwrap()
        } else {
            get_shell_config(&context, None).unwrap()
        };
        assert_eq!(config.shell, alias);
    }
}

#[test]
fn accepts_an_explicitly_configured_shell_alias() {
    let alias = format!("{ALIASES_DIR}\\bash.exe");
    let probe = FakeProbe::everything_exists();
    let env = environment(&[]);
    assert_eq!(
        get_shell_config(&windows_context(&env, &probe), Some(&alias))
            .unwrap()
            .shell,
        alias
    );
}

#[test]
fn still_rejects_path_results_that_fail_the_existence_check() {
    let windows_power_shell = "D:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
    let alias = format!("{ALIASES_DIR}\\pwsh.exe");
    let probe = FakeProbe::only(&[windows_power_shell]).with_runs({
        let alias = alias.clone();
        move |_, args| {
            if args == ["pwsh.exe"] {
                found(&alias)
            } else {
                found(windows_power_shell)
            }
        }
    });
    let env = environment(&[]);
    assert_eq!(
        get_power_shell_config(&windows_context(&env, &probe))
            .unwrap()
            .shell,
        windows_power_shell
    );
}

fn unix_context<'a>(
    environment: &'a pixy_core::core::session_environment::SessionEnvironment,
    probe: &'a FakeProbe,
) -> ShellContext<'a> {
    ShellContext {
        platform: HostPlatform::Linux,
        environment,
        probe,
    }
}

#[test]
fn accepts_bin_bash_when_access_succeeds() {
    let probe = FakeProbe::everything_exists();
    let env = environment(&[]);
    assert_eq!(
        get_shell_config(&unix_context(&env, &probe), None)
            .unwrap()
            .shell,
        "/bin/bash"
    );
}

#[test]
fn falls_back_to_bash_on_path_when_bin_bash_fails_access() {
    let probe = FakeProbe::only(&[]).with_runs(|_, _| found("/usr/local/bin/bash\n"));
    let env = environment(&[]);
    assert_eq!(
        get_shell_config(&unix_context(&env, &probe), None)
            .unwrap()
            .shell,
        "/usr/local/bin/bash"
    );
}

#[test]
fn rejects_an_explicitly_configured_shell_path_that_fails_access() {
    let probe = FakeProbe::only(&[]).with_runs(|_, _| not_found());
    let env = environment(&[]);
    let error = get_shell_config(&unix_context(&env, &probe), Some("/missing/bash")).unwrap_err();
    assert_eq!(error.0, "Custom shell path not found: /missing/bash");
}
