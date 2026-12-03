use std::path::MAIN_SEPARATOR;

/// Operating system names as Node reports them in `process.platform`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostPlatform {
    Darwin,
    Linux,
    Win32,
    Android,
    Other,
}

impl HostPlatform {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "macos" => Self::Darwin,
            "linux" => Self::Linux,
            "windows" => Self::Win32,
            "android" => Self::Android,
            _ => Self::Other,
        }
    }

    pub fn as_node_str(self) -> &'static str {
        match self {
            Self::Darwin => "darwin",
            Self::Linux => "linux",
            Self::Win32 => "win32",
            Self::Android => "android",
            Self::Other => "other",
        }
    }

    pub fn is_windows(self) -> bool {
        self == Self::Win32
    }

    pub fn path_separator(self) -> char {
        if self.is_windows() { '\\' } else { '/' }
    }

    pub fn native_separator() -> char {
        MAIN_SEPARATOR
    }
}

/// CPU architecture names as Node reports them in `process.arch`.
pub fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        "arm" => "arm",
        other => other,
    }
}

/// The operating system temp directory, as `os.tmpdir()` reports it, read through the session environment.
pub fn temp_dir(
    platform: HostPlatform,
    environment: &crate::core::session_environment::SessionEnvironment,
) -> std::path::PathBuf {
    let non_empty = |name: &str| environment.env(name).filter(|value| !value.is_empty());
    if platform.is_windows() {
        let dir = non_empty("TEMP")
            .or_else(|| non_empty("TMP"))
            .unwrap_or_else(|| {
                format!(
                    "{}\\temp",
                    non_empty("SystemRoot")
                        .or_else(|| non_empty("windir"))
                        .unwrap_or_else(|| "C:\\Windows".to_owned())
                )
            });
        let trimmed = dir.trim_end_matches('\\');
        let dir = if trimmed.ends_with(':') || trimmed.is_empty() {
            dir.as_str()
        } else {
            trimmed
        };
        if super::win32_path::is_absolute(dir) || dir.ends_with(':') {
            return std::path::PathBuf::from(dir);
        }
        return std::path::PathBuf::from(super::win32_path::resolve(
            dir,
            &environment.cwd().to_string_lossy(),
        ));
    }
    let dir = non_empty("TMPDIR")
        .or_else(|| non_empty("TMP"))
        .or_else(|| non_empty("TEMP"))
        .unwrap_or_else(|| {
            if platform == HostPlatform::Android {
                "/data/local/tmp".to_owned()
            } else {
                "/tmp".to_owned()
            }
        });
    let trimmed = dir.trim_end_matches('/');
    let dir = std::path::PathBuf::from(if trimmed.is_empty() { "/" } else { trimmed });
    if dir.is_absolute() {
        dir
    } else {
        environment.cwd().join(dir)
    }
}
