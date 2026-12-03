use std::path::MAIN_SEPARATOR;

fn is_separator(ch: char) -> bool {
    ch == '/' || (cfg!(windows) && ch == '\\')
}

pub(crate) fn is_absolute(path: &str) -> bool {
    let mut chars = path.chars();
    match chars.next() {
        Some(first) if is_separator(first) => true,
        Some(drive) if cfg!(windows) && drive.is_ascii_alphabetic() => {
            chars.next() == Some(':') && chars.next().is_some_and(is_separator)
        }
        _ => false,
    }
}

fn split_win32_root(path: &str) -> (String, bool, &str) {
    let bytes = path.as_bytes();
    let separator = |index: usize| matches!(bytes.get(index), Some(b'/' | b'\\'));
    if separator(0) && separator(1) {
        let after = &path[2..];
        let mut segments = after.splitn(3, ['/', '\\']);
        if let (Some(server), Some(share)) = (segments.next(), segments.next())
            && !server.is_empty()
            && !share.is_empty()
        {
            let consumed = 2 + server.len() + 1 + share.len();
            return (format!("\\\\{server}\\{share}"), true, &path[consumed..]);
        }
        return (String::new(), true, &path[1..]);
    }
    if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') {
        let device = path[..2].to_string();
        return (device, separator(2), &path[2..]);
    }
    (String::new(), separator(0), path)
}

fn normalize_win32(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let (device, rooted, rest) = split_win32_root(path);
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            _ => parts.push(part),
        }
    }
    let mut joined = parts.join("\\");
    if path.ends_with(['/', '\\']) && !joined.is_empty() {
        joined.push('\\');
    }
    let root = if rooted { "\\" } else { "" };
    if joined.is_empty() && !rooted && device.is_empty() {
        return ".".into();
    }
    if joined.is_empty() && !rooted {
        return format!("{device}.");
    }
    format!("{device}{root}{joined}")
}

pub fn join_win32(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\\");
    if joined.is_empty() {
        ".".into()
    } else {
        normalize_win32(&joined)
    }
}

fn normalize(path: &str) -> String {
    if cfg!(windows) {
        return normalize_win32(path);
    }
    if path.is_empty() {
        return ".".into();
    }
    let rooted = path.starts_with(is_separator);
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(is_separator) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            _ => parts.push(part),
        }
    }
    let separator = MAIN_SEPARATOR.to_string();
    let mut joined = parts.join(&separator);
    if path.ends_with(is_separator) && !joined.is_empty() {
        joined.push(MAIN_SEPARATOR);
    }
    match (rooted, joined.is_empty()) {
        (true, _) => format!("{MAIN_SEPARATOR}{joined}"),
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

pub(crate) fn join(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(std::path::MAIN_SEPARATOR_STR);
    if joined.is_empty() {
        ".".into()
    } else {
        normalize(&joined)
    }
}

pub(crate) fn dirname(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let trimmed = path.trim_end_matches(is_separator);
    if trimmed.is_empty() {
        return MAIN_SEPARATOR.to_string();
    }
    match trimmed.rfind(is_separator) {
        None => ".".into(),
        Some(index) => {
            let head = trimmed[..index].trim_end_matches(is_separator);
            if head.is_empty() {
                MAIN_SEPARATOR.to_string()
            } else {
                head.to_string()
            }
        }
    }
}

pub(crate) fn basename(path: &str) -> String {
    let trimmed = path.trim_end_matches(is_separator);
    match trimmed.rfind(is_separator) {
        None => trimmed.to_string(),
        Some(index) => trimmed[index + 1..].to_string(),
    }
}
