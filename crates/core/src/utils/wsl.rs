use std::io;

use super::platform::HostPlatform;
use crate::core::session_environment::SessionEnvironment;

/// Whether this process runs inside Windows Subsystem for Linux.
///
/// The WSL variables are only set in shells started through `wsl.exe`. Processes started by a systemd service
/// lack them, so the kernel release is the fallback.
pub fn is_wsl_with(
    platform: HostPlatform,
    env: &dyn Fn(&str) -> Option<String>,
    read_proc_version: &dyn Fn() -> io::Result<String>,
) -> bool {
    if platform != HostPlatform::Linux {
        return false;
    }
    if ["WSL_DISTRO_NAME", "WSL_INTEROP", "WSLENV"]
        .iter()
        .any(|name| env(name).is_some_and(|value| !value.is_empty()))
    {
        return true;
    }
    match read_proc_version() {
        Ok(release) => {
            let release = release.to_lowercase();
            release.contains("microsoft") || release.contains("wsl")
        }
        Err(_) => false,
    }
}

pub fn is_wsl(platform: HostPlatform, environment: &SessionEnvironment) -> bool {
    is_wsl_with(platform, &|name| environment.env(name), &|| {
        std::fs::read_to_string("/proc/version")
    })
}
