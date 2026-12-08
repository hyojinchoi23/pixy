use std::{
    ffi::OsStr,
    io,
    path::{Component, Path, PathBuf},
};

use crate::APP_CONFIG_DIR;

pub fn resolve_agent_dir(
    override_value: Option<&OsStr>,
    home_dir: Option<&Path>,
    base_dir: Option<&Path>,
) -> io::Result<PathBuf> {
    let home = || {
        home_dir.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "The home directory is unknown, so set PIXY_CODING_AGENT_DIR.",
            )
        })
    };
    let path = match override_value.filter(|value| !value.is_empty()) {
        None => home()?.join(APP_CONFIG_DIR).join("agent"),
        Some(value) => {
            let path = Path::new(value);
            let relative = path.strip_prefix("~").ok();
            #[cfg(unix)]
            let relative = relative.or_else(|| {
                use std::os::unix::ffi::OsStrExt;

                value
                    .as_bytes()
                    .strip_prefix(b"~\\")
                    .map(|rest| Path::new(OsStr::from_bytes(rest)))
            });
            if let Some(relative) = relative {
                if relative.as_os_str().is_empty() {
                    home()?.to_owned()
                } else {
                    normalize_home_path(&home()?.join(relative))
                }
            } else if let Some(url) = value.to_str().and_then(|s| s.strip_prefix("file://")) {
                return file_url_path(url, cfg!(windows)).map(PathBuf::from);
            } else if let Some(path) = value
                .to_str()
                .filter(|_| cfg!(windows))
                .and_then(windows_shell_path)
            {
                return Ok(PathBuf::from(path));
            } else {
                path.to_owned()
            }
        }
    };
    Ok(match base_dir {
        Some(base) if !path.is_absolute() => base.join(path),
        _ => path,
    })
}

fn normalize_home_path(path: &Path) -> PathBuf {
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

fn windows_shell_path(path: &str) -> Option<String> {
    let path = path.strip_prefix('/').filter(|path| !path.contains('\\'))?;
    let (first, rest) = path.split_once('/').unwrap_or((path, ""));
    let (drive, rest) =
        if first.eq_ignore_ascii_case("mnt") || first.eq_ignore_ascii_case("cygdrive") {
            rest.split_once('/').unwrap_or((rest, ""))
        } else {
            (first, rest)
        };
    match drive.as_bytes() {
        [letter] if letter.is_ascii_alphabetic() => Some(format!(
            "{}:\\{}",
            char::from(letter.to_ascii_uppercase()),
            rest.trim_start_matches('/').replace('/', "\\")
        )),
        _ => None,
    }
}

fn file_url_path(location: &str, windows: bool) -> io::Result<String> {
    fn drive_letter(text: &str) -> Option<char> {
        match text.as_bytes() {
            [letter, b':' | b'|'] if letter.is_ascii_alphabetic() => Some(char::from(*letter)),
            _ => None,
        }
    }

    let location = location
        .trim_end_matches(|ch| ch <= ' ')
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .replace(['\t', '\n', '\r'], "")
        .replace('\\', "/");
    let (host, path) = location.split_once('/').unwrap_or((&location, ""));
    let (host, path) = if drive_letter(host).is_some() {
        ("", location.as_str())
    } else {
        (host, path)
    };
    let host = decode_url_segment(host, true)?;
    let remote = !host.is_empty() && !host.eq_ignore_ascii_case("localhost");
    if remote && (!windows || host.contains([' ', '%', ':', '@', '[', ']', '<', '>', '^', '|'])) {
        return Err(invalid_file_url());
    }

    let mut segments = path.split('/').peekable();
    let prefix = if remote {
        format!(r"\\{}", host.to_ascii_lowercase())
    } else if windows {
        let drive = decode_url_segment(segments.next().unwrap_or_default(), true)?;
        let letter = drive_letter(&drive).ok_or_else(invalid_file_url)?;
        format!("{letter}:")
    } else {
        String::new()
    };
    let separator = if windows { "\\" } else { "/" };
    let mut parts = Vec::new();
    while let Some(segment) = segments.next() {
        let segment = decode_url_segment(segment, windows)?;
        match segment.as_str() {
            "." | ".." => {
                if segment == ".." {
                    parts.pop();
                }
                if segments.peek().is_none() {
                    parts.push(String::new());
                }
            }
            _ => parts.push(segment),
        }
    }
    if remote && parts.first().is_none_or(String::is_empty) {
        return Err(invalid_file_url());
    }
    Ok(format!("{prefix}{separator}{}", parts.join(separator)))
}

fn decode_url_segment(segment: &str, windows: bool) -> io::Result<String> {
    let mut bytes = segment.bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let mut hex = || {
                bytes
                    .next()
                    .and_then(|digit| char::from(digit).to_digit(16))
                    .ok_or_else(invalid_file_url)
            };
            (hex()? * 16 + hex()?) as u8
        } else {
            byte
        };
        if matches!(byte, 0 | b'/') || (windows && byte == b'\\') {
            return Err(invalid_file_url());
        }
        decoded.push(byte);
    }
    String::from_utf8(decoded).map_err(|_| invalid_file_url())
}

fn invalid_file_url() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid file URL")
}

#[cfg(test)]
mod tests {
    use super::{file_url_path, windows_shell_path};

    #[test]
    fn windows_special_paths_use_native_separators() {
        let expected = r"C:\data\agent dir";
        assert_eq!(
            file_url_path("/C:/data/agent%20dir", true).unwrap(),
            expected
        );
        assert_eq!(
            windows_shell_path("/c/data/agent dir").as_deref(),
            Some(expected)
        );
        assert_eq!(
            file_url_path("server/share/./agent%20dir", true).unwrap(),
            r"\\server\share\agent dir"
        );
        assert!(file_url_path("/C:/a%5Cb", true).is_err());
    }
}
