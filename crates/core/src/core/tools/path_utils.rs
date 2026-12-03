use std::{
    fmt, io,
    path::{Path, PathBuf},
};

use futures::future::BoxFuture;
use unicode_normalization::UnicodeNormalization;

use crate::utils::{
    paths::{PathInputOptions, normalize_components, normalize_path_with},
    platform::HostPlatform,
    win32_path,
};

const NARROW_NO_BREAK_SPACE: char = '\u{202f}';

pub type FileFuture<'a, T> = BoxFuture<'a, Result<T, FileError>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileError {
    pub code: Option<String>,
    pub message: String,
}

impl FileError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }

    pub fn with_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: Some(code.into()),
            message: message.into(),
        }
    }

    pub fn from_io(error: &io::Error, syscall: &str, path: &Path) -> Self {
        let kind =
            if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied && path.is_dir() {
                io::ErrorKind::IsADirectory
            } else {
                error.kind()
            };
        let known = match kind {
            io::ErrorKind::NotFound => Some(("ENOENT", "no such file or directory")),
            io::ErrorKind::PermissionDenied => Some(("EACCES", "permission denied")),
            io::ErrorKind::AlreadyExists => Some(("EEXIST", "file already exists")),
            io::ErrorKind::NotADirectory => Some(("ENOTDIR", "not a directory")),
            io::ErrorKind::IsADirectory => Some(("EISDIR", "illegal operation on a directory")),
            io::ErrorKind::DirectoryNotEmpty => Some(("ENOTEMPTY", "directory not empty")),
            io::ErrorKind::ReadOnlyFilesystem => Some(("EROFS", "read-only file system")),
            _ => None,
        };
        match known {
            Some((code, text)) => Self::with_code(
                code,
                format!("{code}: {text}, {syscall} '{}'", path.display()),
            ),
            None => Self::new(error.to_string()),
        }
    }

    pub fn describe(&self) -> String {
        match &self.code {
            Some(code) => format!("Error code: {code}"),
            None => format!("Error: {}", self.message),
        }
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FileError {}

fn input_options() -> PathInputOptions {
    PathInputOptions {
        normalize_unicode_spaces: true,
        strip_at_prefix: true,
        ..PathInputOptions::default()
    }
}

pub fn expand_path(file_path: &str, home_dir: &Path) -> io::Result<String> {
    normalize_path_with(
        HostPlatform::current(),
        file_path,
        &input_options(),
        home_dir,
    )
}

pub fn resolve_to_cwd(file_path: &str, cwd: &Path, home_dir: &Path) -> io::Result<PathBuf> {
    let platform = HostPlatform::current();
    let normalized = PathBuf::from(normalize_path_with(
        platform,
        file_path,
        &input_options(),
        home_dir,
    )?);
    if platform.is_windows() {
        let base = normalize_path_with(
            platform,
            &cwd.to_string_lossy(),
            &PathInputOptions::default(),
            home_dir,
        )?;
        return Ok(PathBuf::from(win32_path::resolve(
            &normalized.to_string_lossy(),
            &base,
        )));
    }
    let joined = if normalized.is_absolute() {
        normalized
    } else {
        let base = normalize_path_with(
            platform,
            &cwd.to_string_lossy(),
            &PathInputOptions::default(),
            home_dir,
        )?;
        PathBuf::from(base).join(normalized)
    };
    Ok(normalize_components(&joined))
}

fn try_macos_screenshot_path(file_path: &str) -> String {
    let bytes = file_path.as_bytes();
    let mut result = String::with_capacity(file_path.len());
    let mut copied = 0;
    let mut index = 0;
    while index + 3 < bytes.len() {
        let is_meridiem = bytes[index] == b' '
            && matches!(bytes[index + 1], b'a' | b'A' | b'p' | b'P')
            && matches!(bytes[index + 2], b'm' | b'M')
            && bytes[index + 3] == b'.';
        if is_meridiem {
            result.push_str(&file_path[copied..index]);
            result.push(NARROW_NO_BREAK_SPACE);
            result.push_str(&file_path[index + 1..index + 4]);
            index += 4;
            copied = index;
        } else {
            index += 1;
        }
    }
    result.push_str(&file_path[copied..]);
    result
}

fn try_nfd_variant(file_path: &str) -> String {
    file_path.nfd().collect()
}

fn try_curly_quote_variant(file_path: &str) -> String {
    file_path.replace('\'', "\u{2019}")
}

fn read_path_variants(resolved: &str) -> Vec<String> {
    let nfd = try_nfd_variant(resolved);
    [
        try_macos_screenshot_path(resolved),
        nfd.clone(),
        try_curly_quote_variant(resolved),
        try_curly_quote_variant(&nfd),
    ]
    .into_iter()
    .filter(|variant| variant != resolved)
    .collect()
}

fn file_exists(file_path: &Path) -> bool {
    std::fs::metadata(file_path).is_ok()
}

pub async fn path_exists(file_path: &Path) -> bool {
    tokio::fs::metadata(file_path).await.is_ok()
}

pub fn resolve_read_path(file_path: &str, cwd: &Path, home_dir: &Path) -> io::Result<PathBuf> {
    let resolved = resolve_to_cwd(file_path, cwd, home_dir)?;
    if file_exists(&resolved) {
        return Ok(resolved);
    }
    let text = resolved.to_string_lossy().into_owned();
    Ok(read_path_variants(&text)
        .into_iter()
        .map(PathBuf::from)
        .find(|variant| file_exists(variant))
        .unwrap_or(resolved))
}

pub async fn resolve_read_path_async(
    file_path: &str,
    cwd: &Path,
    home_dir: &Path,
) -> io::Result<PathBuf> {
    let resolved = resolve_to_cwd(file_path, cwd, home_dir)?;
    if path_exists(&resolved).await {
        return Ok(resolved);
    }
    let text = resolved.to_string_lossy().into_owned();
    for variant in read_path_variants(&text) {
        let variant = PathBuf::from(variant);
        if path_exists(&variant).await {
            return Ok(variant);
        }
    }
    Ok(resolved)
}
