use std::{cell::Cell, io};

use pixy_core::utils::{platform::HostPlatform, wsl::is_wsl_with};

const WSL2_RELEASE: &str =
    "Linux version 6.6.87.2-microsoft-standard-WSL2 (root@...) #1 SMP PREEMPT_DYNAMIC";
const LINUX_RELEASE: &str =
    "Linux version 6.8.0-45-generic (buildd@...) #45-Ubuntu SMP PREEMPT_DYNAMIC";

fn env_with(name: &'static str, value: &'static str) -> impl Fn(&str) -> Option<String> {
    move |key| (key == name).then(|| value.to_owned())
}

#[test]
fn detects_wsl_from_variables_without_reading_proc_version() {
    for (name, value) in [
        ("WSL_DISTRO_NAME", "Ubuntu"),
        ("WSL_INTEROP", "/run/WSL/123_interop"),
        ("WSLENV", "WT_SESSION/u"),
    ] {
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Ok(LINUX_RELEASE.to_owned())
        };
        assert!(is_wsl_with(
            HostPlatform::Linux,
            &env_with(name, value),
            &read
        ));
        assert_eq!(reads.get(), 0);
    }
}

#[test]
fn detects_wsl_from_the_kernel_release_when_the_wsl_variables_are_missing() {
    let read = || Ok(WSL2_RELEASE.to_owned());
    assert!(is_wsl_with(HostPlatform::Linux, &|_| None, &read));
}

#[test]
fn is_false_on_plain_linux_and_when_proc_version_cannot_be_read() {
    let plain = || Ok(LINUX_RELEASE.to_owned());
    assert!(!is_wsl_with(HostPlatform::Linux, &|_| None, &plain));
    let missing = || Err(io::Error::from(io::ErrorKind::NotFound));
    assert!(!is_wsl_with(HostPlatform::Linux, &|_| None, &missing));
}

#[test]
fn is_false_on_other_platforms_even_with_wsl_variables_set() {
    let reads = Cell::new(0);
    let read = || {
        reads.set(reads.get() + 1);
        Ok(WSL2_RELEASE.to_owned())
    };
    assert!(!is_wsl_with(
        HostPlatform::Win32,
        &env_with("WSLENV", "WT_SESSION/u"),
        &read
    ));
    assert!(!is_wsl_with(
        HostPlatform::Darwin,
        &env_with("WSL_DISTRO_NAME", "Ubuntu"),
        &read
    ));
    assert_eq!(reads.get(), 0);
}
