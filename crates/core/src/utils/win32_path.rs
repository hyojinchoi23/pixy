/// Windows path rules (`node:path` win32) that work on every host.
fn is_sep(ch: char) -> bool {
    ch == '\\' || ch == '/'
}

struct Root<'a> {
    device: String,
    absolute: bool,
    rest: &'a str,
}

fn parse_root(path: &str) -> Root<'_> {
    let chars: Vec<char> = path.chars().collect();
    let byte_at = |count: usize| -> usize { chars[..count].iter().map(|ch| ch.len_utf8()).sum() };
    if chars.first().is_some_and(|ch| is_sep(*ch)) {
        if chars.get(1).is_some_and(|ch| is_sep(*ch)) {
            let mut index = 2;
            let server_start = index;
            while index < chars.len() && !is_sep(chars[index]) {
                index += 1;
            }
            if index < chars.len() && index > server_start {
                let server: String = chars[server_start..index].iter().collect();
                index += 1;
                let share_start = index;
                while index < chars.len() && !is_sep(chars[index]) {
                    index += 1;
                }
                if index > share_start {
                    let share: String = chars[share_start..index].iter().collect();
                    let consumed = if index < chars.len() {
                        index + 1
                    } else {
                        index
                    };
                    return Root {
                        device: format!("\\\\{server}\\{share}"),
                        absolute: true,
                        rest: &path[byte_at(consumed)..],
                    };
                }
            }
        }
        return Root {
            device: String::new(),
            absolute: true,
            rest: &path[1..],
        };
    }
    if chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
        let device: String = chars[..2].iter().collect();
        if chars.get(2).is_some_and(|ch| is_sep(*ch)) {
            return Root {
                device,
                absolute: true,
                rest: &path[3..],
            };
        }
        return Root {
            device,
            absolute: false,
            rest: &path[2..],
        };
    }
    Root {
        device: String::new(),
        absolute: false,
        rest: path,
    }
}

fn normalize_tail(tail: &str, allow_above_root: bool) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in tail.split(is_sep) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if allow_above_root {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    parts.join("\\")
}

pub fn is_absolute(path: &str) -> bool {
    parse_root(path).absolute
}

pub fn normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let root = parse_root(path);
    let mut tail = normalize_tail(root.rest, !root.absolute);
    if tail.is_empty() && !root.absolute {
        tail = ".".into();
    }
    if !tail.is_empty() && path.ends_with(is_sep) {
        tail.push('\\');
    }
    match (root.device.is_empty(), root.absolute) {
        (true, true) => format!("\\{tail}"),
        (true, false) => tail,
        (false, true) => format!("{}\\{tail}", root.device),
        (false, false) => format!("{}{tail}", root.device),
    }
}

pub fn join(parts: &[&str]) -> String {
    let joined: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|part| !part.is_empty())
        .collect();
    if joined.is_empty() {
        return ".".into();
    }
    normalize(&joined.join("\\"))
}

/// Resolve `path` against `cwd`, which must be absolute for relative inputs.
pub fn resolve(path: &str, cwd: &str) -> String {
    let target = parse_root(path);
    let base = parse_root(cwd);
    let (device, absolute, rest) = if target.absolute && !target.device.is_empty() {
        (target.device, true, target.rest.to_owned())
    } else if target.absolute {
        (base.device, base.absolute, target.rest.to_owned())
    } else if !target.device.is_empty() {
        if base.absolute && base.device.eq_ignore_ascii_case(&target.device) {
            (base.device, true, format!("{}\\{}", base.rest, target.rest))
        } else {
            (target.device, true, target.rest.to_owned())
        }
    } else {
        (
            base.device,
            base.absolute,
            format!("{}\\{}", base.rest, target.rest),
        )
    };
    let tail = normalize_tail(&rest, false);
    match (device.is_empty(), absolute) {
        (true, true) => format!("\\{tail}"),
        (true, false) => tail,
        (false, true) if tail.is_empty() => format!("{device}\\"),
        (false, true) => format!("{device}\\{tail}"),
        (false, false) => format!("{device}{tail}"),
    }
}

pub fn sep() -> char {
    '\\'
}
