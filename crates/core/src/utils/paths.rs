use std::{
    fs, io,
    path::{MAIN_SEPARATOR, Path, PathBuf},
    time::SystemTime,
};

use url::Url;

use super::{platform::HostPlatform, text::trim_js, win32_path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileRevision {
    identity: (u64, u64),
    size: u64,
    pub(crate) modified: SystemTime,
    changed: (i64, i64),
}

impl FileRevision {
    pub(crate) fn same_file(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

pub(crate) fn get_file_revision(path: &Path) -> Option<FileRevision> {
    file_revision(path).ok()
}

pub(crate) fn file_revision(path: &Path) -> io::Result<FileRevision> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let info = fs::metadata(path)?;
        Ok(FileRevision {
            identity: (info.dev(), info.ino()),
            size: info.len(),
            modified: info.modified()?,
            changed: (info.ctime(), info.ctime_nsec()),
        })
    }
    #[cfg(windows)]
    {
        use std::{
            mem,
            os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        };
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_READ_ATTRIBUTES, FileBasicInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx,
        };

        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let handle = file.as_raw_handle();
        let mut identity = BY_HANDLE_FILE_INFORMATION::default();
        let mut times = FILE_BASIC_INFO::default();
        // SAFETY: The handle stays open and both output buffers have the layout and size required by the API.
        if unsafe {
            GetFileInformationByHandle(handle, &mut identity) == 0
                || GetFileInformationByHandleEx(
                    handle,
                    FileBasicInfo,
                    (&mut times as *mut FILE_BASIC_INFO).cast(),
                    mem::size_of::<FILE_BASIC_INFO>() as u32,
                ) == 0
        } {
            return Err(io::Error::last_os_error());
        }
        let info = file.metadata()?;
        Ok(FileRevision {
            identity: (
                u64::from(identity.dwVolumeSerialNumber),
                (u64::from(identity.nFileIndexHigh) << 32) | u64::from(identity.nFileIndexLow),
            ),
            size: info.len(),
            modified: info.modified()?,
            changed: (times.ChangeTime, 0),
        })
    }
}

pub fn normalize_path(
    input: &Path,
    home_dir: Option<&Path>,
    working_dir: Option<&Path>,
) -> io::Result<PathBuf> {
    normalize_path_on(input, home_dir, working_dir, cfg!(windows))
}

fn normalize_path_on(
    input: &Path,
    home_dir: Option<&Path>,
    working_dir: Option<&Path>,
    windows: bool,
) -> io::Result<PathBuf> {
    let mut path = input.to_path_buf();
    if let Some(text) = input.to_str() {
        if text.starts_with("file://") {
            let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid file URL");
            let url = Url::parse(text).map_err(|_| invalid())?;
            let mut bytes = url.path().as_bytes().iter().copied();
            while let Some(byte) = bytes.next() {
                if byte == b'%' {
                    match (bytes.next(), bytes.next()) {
                        (Some(b'2'), Some(b'f' | b'F')) => return Err(invalid()),
                        (Some(b'5'), Some(b'c' | b'C')) if windows => return Err(invalid()),
                        (Some(x), Some(y)) if x.is_ascii_hexdigit() && y.is_ascii_hexdigit() => {}
                        _ => return Err(invalid()),
                    }
                }
            }
            path = url.to_file_path().map_err(|()| invalid())?;
            if path.to_str().is_none() {
                return Err(invalid());
            }
        } else if let Some(relative) = text.strip_prefix('~').filter(|rest| {
            rest.is_empty() || rest.starts_with('/') || (windows && rest.starts_with('\\'))
        }) {
            if let Some(home_dir) = home_dir {
                let relative =
                    relative.trim_start_matches(|ch| ch == '/' || (windows && ch == '\\'));
                path = if relative.is_empty() {
                    home_dir.to_owned()
                } else {
                    normalize_components(&home_dir.join(relative))
                };
            }
        } else if windows && let Some(normalized) = normalize_windows_shell_path(text) {
            path = normalized;
        }
    }
    if let Some(working_dir) = working_dir {
        path = working_dir.join(path);
    }
    Ok(path)
}

fn normalize_windows_shell_path(text: &str) -> Option<PathBuf> {
    let text = text.strip_prefix('/')?;
    if text.contains('\\') {
        return None;
    }
    let text = match text.split_once('/') {
        Some((prefix, rest))
            if prefix.eq_ignore_ascii_case("mnt") || prefix.eq_ignore_ascii_case("cygdrive") =>
        {
            rest
        }
        _ => text,
    };
    let (drive, rest) = text.split_once('/').unwrap_or((text, ""));
    (drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
        .then(|| PathBuf::from(format!("{}:\\", drive.to_ascii_uppercase())).join(rest))
}

pub fn resolve_path(
    input: &Path,
    environment: &crate::core::session_environment::SessionEnvironment,
) -> io::Result<PathBuf> {
    let path = normalize_path(input, Some(environment.home_dir()), Some(environment.cwd()))?;
    Ok(normalize_components(&path))
}

pub fn normalize_components(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if result.file_name().is_some_and(|name| name != "..") => {
                result.pop();
            }
            Component::ParentDir if result.has_root() => {}
            other => result.push(other),
        }
    }
    result
}

pub(crate) fn paths_equal(
    left: &Path,
    right: &Path,
    environment: &crate::core::session_environment::SessionEnvironment,
) -> bool {
    paths_equal_for_platform(left, right, environment, cfg!(windows))
}

pub(crate) fn paths_equal_for_platform(
    left: &Path,
    right: &Path,
    environment: &crate::core::session_environment::SessionEnvironment,
    windows: bool,
) -> bool {
    let (Ok(left), Ok(right)) = (
        resolve_path(left, environment),
        resolve_path(right, environment),
    ) else {
        return false;
    };
    if windows {
        left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
    } else {
        left == right
    }
}

#[derive(Clone, Debug, Default)]
pub struct PathInputOptions {
    pub trim: bool,
    pub expand_tilde: Option<bool>,
    pub home_dir: Option<String>,
    pub strip_at_prefix: bool,
    pub normalize_unicode_spaces: bool,
}

fn is_unicode_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{a0}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// Turn a Windows extended-length path (`\\?\C:\dir`, `\\?\UNC\host\share`) into the plain form Node reports.
/// Other paths, including verbatim paths that have no plain equivalent, are returned unchanged.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_owned();
    };
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return path.to_owned();
    };
    if let Some(share) = rest.strip_prefix("UNC\\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return PathBuf::from(rest);
    }
    path.to_owned()
}

/// Path text a plugin passes to `pi.fs` or `pi.exec`: Node accepts `/` as a separator on Windows,
/// so it is mapped to `\` there, and extended-length prefixes are dropped.
pub fn plugin_path_text(raw: &str, windows: bool) -> String {
    if !windows {
        return raw.to_owned();
    }
    let plain = strip_verbatim_prefix(Path::new(raw));
    let text = plain.to_string_lossy();
    if text.starts_with(r"\\?\") {
        return text.into_owned();
    }
    text.replace('/', "\\")
}

/// Resolve a path to its canonical (real) form, following symlinks.
/// Falls back to the raw path if resolution fails, so callers never crash on missing entries.
/// On Windows the extended-length prefix is removed.
pub fn canonicalize_path(path: &Path) -> PathBuf {
    match fs::canonicalize(path) {
        Ok(real) if cfg!(windows) => strip_verbatim_prefix(&real),
        Ok(real) => real,
        Err(_) => path.to_owned(),
    }
}

fn posix_resolve(path: &str, cwd: &str) -> String {
    let full = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("{cwd}/{path}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

fn platform_resolve(platform: HostPlatform, path: &str, cwd: &str) -> String {
    if platform.is_windows() {
        win32_path::resolve(path, cwd)
    } else {
        posix_resolve(path, cwd)
    }
}

/// Key for comparing filesystem paths: the resolved absolute path, case-folded on Windows.
/// Does not touch the filesystem. Use only for comparison, never for display or filesystem access.
pub fn get_path_comparison_key(platform: HostPlatform, path: &str, cwd: &str) -> String {
    let resolved = platform_resolve(platform, path, cwd);
    if platform.is_windows() {
        resolved.to_lowercase()
    } else {
        resolved
    }
}

/// True when both paths name the same location (see `get_path_comparison_key`).
pub fn paths_equal_on(platform: HostPlatform, left: &str, right: &str, cwd: &str) -> bool {
    get_path_comparison_key(platform, left, cwd) == get_path_comparison_key(platform, right, cwd)
}

/// True when `child` is `parent` or inside it (see `get_path_comparison_key`).
pub fn is_path_within(platform: HostPlatform, parent: &str, child: &str, cwd: &str) -> bool {
    let parent_key = get_path_comparison_key(platform, parent, cwd);
    let child_key = get_path_comparison_key(platform, child, cwd);
    if child_key == parent_key {
        return true;
    }
    let separator = platform.path_separator();
    if parent_key.ends_with(separator) {
        child_key.starts_with(&parent_key)
    } else {
        child_key.starts_with(&format!("{parent_key}{separator}"))
    }
}

fn is_platform_absolute(platform: HostPlatform, path: &str) -> bool {
    if platform.is_windows() {
        win32_path::is_absolute(path)
    } else {
        path.starts_with('/')
    }
}

/// Replace a leading home directory with `~` for display. Relative paths are returned unchanged.
pub fn shorten_home_path(platform: HostPlatform, path: &str, home_dir: &str, cwd: &str) -> String {
    if home_dir.is_empty()
        || !is_platform_absolute(platform, path)
        || !is_path_within(platform, home_dir, path, cwd)
    {
        return path.to_owned();
    }
    let resolved_home = platform_resolve(platform, home_dir, cwd);
    let resolved_path = platform_resolve(platform, path, cwd);
    let separator = platform.path_separator();
    let relative = resolved_path
        .get(resolved_home.len()..)
        .unwrap_or("")
        .trim_start_matches(separator);
    if relative.is_empty() {
        "~".to_owned()
    } else {
        format!("~{separator}{relative}")
    }
}

/// True if the value is NOT a package source (`npm:`, `git:`, ...), a built-in extension (`builtin:`),
/// or a remote URL protocol. Bare names, relative paths, and `file:` URLs are considered local.
pub fn is_local_path(value: &str) -> bool {
    let trimmed = trim_js(value);
    ![
        "npm:", "git:", "github:", "http:", "https:", "ssh:", "builtin:",
    ]
    .iter()
    .any(|prefix| trimmed.starts_with(prefix))
}

/// Convert Git Bash, MSYS, Cygwin, and WSL drive paths to a form native Windows APIs accept.
pub fn normalize_windows_shell_path_text(file_path: &str) -> String {
    if !file_path.starts_with('/') || file_path.starts_with("//") || file_path.contains('\\') {
        return file_path.to_owned();
    }
    let rest = &file_path[1..];
    let rest = ["mnt/", "cygdrive/"]
        .iter()
        .find_map(|prefix| rest.strip_prefix(prefix))
        .unwrap_or(rest);
    let mut chars = rest.chars();
    let Some(drive) = chars.next().filter(char::is_ascii_alphabetic) else {
        return file_path.to_owned();
    };
    let remainder = chars.as_str();
    let suffix = match remainder {
        "" => "",
        other => match other.strip_prefix('/') {
            Some(suffix) => suffix,
            None => return file_path.to_owned(),
        },
    };
    format!(
        "{}:\\{}",
        drive.to_ascii_uppercase(),
        suffix.replace('/', "\\")
    )
}

pub fn normalize_path_with(
    platform: HostPlatform,
    input: &str,
    options: &PathInputOptions,
    default_home_dir: &Path,
) -> io::Result<String> {
    let mut normalized = if options.trim {
        trim_js(input).to_owned()
    } else {
        input.to_owned()
    };
    if options.normalize_unicode_spaces {
        normalized = normalized
            .chars()
            .map(|ch| if is_unicode_space(ch) { ' ' } else { ch })
            .collect();
    }
    if options.strip_at_prefix && normalized.starts_with('@') {
        normalized.remove(0);
    }
    if platform.is_windows() {
        normalized = normalize_windows_shell_path_text(&normalized);
    }
    if options.expand_tilde.unwrap_or(true) {
        let home = options
            .home_dir
            .clone()
            .unwrap_or_else(|| default_home_dir.to_string_lossy().into_owned());
        if normalized == "~" {
            return Ok(home);
        }
        if normalized.starts_with("~/") || (platform.is_windows() && normalized.starts_with("~\\"))
        {
            let rest = if platform.is_windows() {
                &normalized[2..]
            } else {
                normalized[2..].trim_start_matches('/')
            };
            return Ok(if platform.is_windows() {
                win32_path::join(&[&home, rest])
            } else {
                normalize_components(&Path::new(&home).join(rest))
                    .to_string_lossy()
                    .into_owned()
            });
        }
    }
    if normalized.starts_with("file://") {
        return normalize_path(Path::new(&normalized), None, None)
            .map(|path| path.to_string_lossy().into_owned());
    }
    Ok(normalized)
}

/// Resolve `input` against `base_dir` (a path or a `file:` URL), like `resolvePath(input, baseDir)`.
pub fn resolve_path_in(input: &Path, base_dir: &Path, home_dir: &Path) -> io::Result<PathBuf> {
    resolve_path_in_on(input, base_dir, home_dir, cfg!(windows))
}

pub fn resolve_path_in_on(
    input: &Path,
    base_dir: &Path,
    home_dir: &Path,
    windows: bool,
) -> io::Result<PathBuf> {
    let normalized = normalize_path_on(input, Some(home_dir), None, windows)?;
    let base = normalize_path_on(base_dir, Some(home_dir), None, windows)?;
    let joined = if normalized.is_absolute() {
        normalized
    } else {
        base.join(normalized)
    };
    Ok(normalize_components(&joined))
}

/// Resolve `input` against `base_dir` (default `cwd`) like `resolvePath(input, baseDir, options)`.
pub fn resolve_path_with(
    input: &str,
    base_dir: Option<&Path>,
    options: &PathInputOptions,
    home_dir: &Path,
    cwd: &Path,
) -> io::Result<PathBuf> {
    let home = options
        .home_dir
        .as_deref()
        .map_or_else(|| home_dir.to_owned(), PathBuf::from);
    let normalized = PathBuf::from(normalize_path_with(
        HostPlatform::current(),
        input,
        options,
        home_dir,
    )?);
    if normalized.is_absolute() {
        return Ok(normalize_components(&normalized));
    }
    let base = match base_dir {
        Some(base) => normalize_path(base, Some(&home), None)?,
        None => cwd.to_owned(),
    };
    let base = if base.is_absolute() {
        base
    } else {
        cwd.join(base)
    };
    Ok(normalize_components(&base.join(normalized)))
}

/// The path of `file_path` relative to `cwd`, or `None` when it lies outside `cwd`.
pub fn get_cwd_relative_path(file_path: &Path, cwd: &Path, home_dir: &Path) -> Option<String> {
    let resolved_cwd = resolve_path_in(cwd, Path::new("/"), home_dir).ok()?;
    let resolved_path = resolve_path_in(file_path, &resolved_cwd, home_dir).ok()?;
    let fold = |path: &Path| -> Vec<String> {
        path.components()
            .map(|part| {
                let text = part.as_os_str().to_string_lossy().into_owned();
                if cfg!(windows) {
                    text.to_lowercase()
                } else {
                    text
                }
            })
            .collect()
    };
    let cwd_parts = fold(&resolved_cwd);
    let path_parts = fold(&resolved_path);
    if path_parts.len() < cwd_parts.len() || path_parts[..cwd_parts.len()] != cwd_parts[..] {
        return None;
    }
    let relative: Vec<String> = resolved_path
        .components()
        .skip(cwd_parts.len())
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(if relative.is_empty() {
        ".".to_owned()
    } else {
        relative.join(std::path::MAIN_SEPARATOR_STR)
    })
}

pub fn format_path_relative_to_cwd_or_absolute(
    file_path: &Path,
    cwd: &Path,
    home_dir: &Path,
) -> io::Result<String> {
    let absolute = resolve_path_in(file_path, cwd, home_dir)?;
    let relative = get_cwd_relative_path(&absolute, cwd, home_dir);
    let text = relative.unwrap_or_else(|| absolute.to_string_lossy().into_owned());
    Ok(text.replace(MAIN_SEPARATOR, "/"))
}

pub fn mark_path_ignored_by_cloud_sync(platform: HostPlatform, path: &Path) {
    let (program, attrs): (&str, &[&str]) = match platform {
        HostPlatform::Darwin => (
            "xattr",
            &["com.dropbox.ignored", "com.apple.fileprovider.ignore#P"],
        ),
        HostPlatform::Linux => ("setfattr", &["user.com.dropbox.ignored"]),
        _ => return,
    };
    for attr in attrs {
        let mut command = std::process::Command::new(program);
        if platform == HostPlatform::Darwin {
            command.args(["-w", attr, "1"]);
        } else {
            command.args(["-n", attr, "-v", "1"]);
        }
        let _ = command
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}
