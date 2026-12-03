use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use crate::config::AppConfig;

use super::source_info::{SourceInfo, SourceOrigin, is_synthetic_path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashKind {
    UncaughtException,
    FatalError,
    TerminalLost,
}

impl CrashKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UncaughtException => "uncaught_exception",
            Self::FatalError => "fatal_error",
            Self::TerminalLost => "terminal_lost",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CrashRecord {
    pub timestamp: String,
    pub version: String,
    pub kind: String,
    pub message: String,
    pub stack: Option<String>,
    pub session_file: Option<String>,
    pub cwd: String,
    pub notified: Option<bool>,
}

impl CrashRecord {
    fn from_object(object: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            timestamp: text("timestamp")?,
            message: text("message")?,
            version: text("version").unwrap_or_default(),
            kind: text("kind").unwrap_or_default(),
            stack: text("stack"),
            session_file: text("sessionFile"),
            cwd: text("cwd").unwrap_or_default(),
            notified: object.get("notified").and_then(Value::as_bool),
        })
    }

    fn is_notified(object: &Map<String, Value>) -> bool {
        object.get("notified").is_some_and(|value| match value {
            Value::Bool(flag) => *flag,
            Value::Null => false,
            Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
            Value::String(text) => !text.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        })
    }
}

pub struct CrashInput {
    pub kind: CrashKind,
    pub message: String,
    pub stack: Option<String>,
    pub session_file: Option<String>,
    pub cwd: String,
}

impl CrashInput {
    pub fn from_error(
        kind: CrashKind,
        error: &dyn std::error::Error,
        cwd: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            message: error.to_string(),
            stack: None,
            session_file: None,
            cwd: cwd.into(),
        }
    }
}

pub struct ExtensionStackMetadata {
    pub path: String,
    pub resolved_path: String,
    pub source_info: SourceInfo,
}

const MAX_CRASH_RECORDS: usize = 5;
const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub fn crash_log_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("crashes.json")
}

fn read_raw(path: &Path) -> Vec<Map<String, Value>> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(Value::Array(records)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    records
        .into_iter()
        .filter_map(|record| match record {
            Value::Object(object)
                if object.get("timestamp").is_some_and(Value::is_string)
                    && object.get("message").is_some_and(Value::is_string) =>
            {
                Some(object)
            }
            _ => None,
        })
        .collect()
}

pub fn read_crash_log(path: &Path) -> Vec<CrashRecord> {
    read_raw(path)
        .iter()
        .filter_map(CrashRecord::from_object)
        .collect()
}

fn write_crash_log(records: &[Map<String, Value>], path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let values: Vec<Value> = records.iter().cloned().map(Value::Object).collect();
    let text = serde_json::to_string_pretty(&values).map_err(std::io::Error::other)?;
    fs::write(path, format!("{text}\n"))
}

fn normalize_stack_path(value: &str) -> String {
    value.replace('\\', "/").trim_end_matches('/').to_owned()
}

fn is_drive_path(target: &str) -> bool {
    let bytes = target.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

fn stack_contains_path(stack: &str, target_path: &str, include_descendants: bool) -> bool {
    let target = normalize_stack_path(target_path);
    if target.is_empty() || is_synthetic_path(Path::new(&target)) {
        return false;
    }
    let case_insensitive = is_drive_path(&target);
    let (haystack, needle) = if case_insensitive {
        (stack.to_lowercase(), target.to_lowercase())
    } else {
        (stack.to_owned(), target)
    };
    if include_descendants {
        return haystack.contains(&format!("{needle}/"));
    }
    let mut from = 0;
    while let Some(offset) = haystack[from..].find(&needle) {
        let end = from + offset + needle.len();
        match haystack[end..].chars().next() {
            None => return true,
            Some(next) if next == ':' || next == ')' || next.is_whitespace() => return true,
            Some(_) => {}
        }
        from = end;
    }
    false
}

const URI_RESERVED: &[u8] = b";/?:@&=+$,#";

fn hex_value(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

fn decode_uri(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        let byte = hex_value(*bytes.get(index + 1)?)? * 16 + hex_value(*bytes.get(index + 2)?)?;
        if byte < 0x80 {
            if URI_RESERVED.contains(&byte) {
                out.extend_from_slice(&bytes[index..index + 3]);
            } else {
                out.push(byte);
            }
            index += 3;
            continue;
        }
        let width = match byte {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return None,
        };
        let mut sequence = vec![byte];
        let mut cursor = index + 3;
        for _ in 1..width {
            if bytes.get(cursor) != Some(&b'%') {
                return None;
            }
            sequence.push(
                hex_value(*bytes.get(cursor + 1)?)? * 16 + hex_value(*bytes.get(cursor + 2)?)?,
            );
            cursor += 3;
        }
        let decoded = std::str::from_utf8(&sequence).ok()?;
        out.extend_from_slice(decoded.as_bytes());
        index = cursor;
    }
    String::from_utf8(out).ok()
}

fn is_frame_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.len() < line.len()
        && trimmed
            .strip_prefix("at")
            .and_then(|rest| rest.chars().next())
            .is_some_and(char::is_whitespace)
}

fn is_remote_source(source: &str) -> bool {
    ["npm:", "git:", "http://", "https://", "ssh://"]
        .iter()
        .any(|prefix| source.starts_with(prefix))
}

fn is_script_file(path: &str) -> bool {
    [".js", ".ts", ".cjs", ".cts", ".mjs", ".mts"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

fn is_directory_entry(path: &str) -> bool {
    [
        "/index.js",
        "/index.ts",
        "/index.cjs",
        "/index.cts",
        "/index.mjs",
        "/index.mts",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
}

pub fn find_extension_stack_matches(
    stack: Option<&str>,
    extensions: &[ExtensionStackMetadata],
) -> Vec<String> {
    let Some(stack) = stack.filter(|stack| !stack.is_empty()) else {
        return Vec::new();
    };
    let normalized_stack = stack
        .split('\n')
        .skip(1)
        .filter(|line| is_frame_line(line))
        .map(|line| decode_uri(line).unwrap_or_else(|| line.to_owned()))
        .collect::<Vec<_>>()
        .join("\n")
        .replace('\\', "/");
    let mut matches = Vec::new();
    for extension in extensions {
        let info = &extension.source_info;
        let resolved_path = normalize_stack_path(&extension.resolved_path);
        let is_package = info.origin == SourceOrigin::Package;
        let single_file_package =
            is_package && !is_remote_source(&info.source) && is_script_file(&info.source);
        let package_root = if is_package && !single_file_package {
            info.base_dir
                .as_ref()
                .map(|dir| dir.to_string_lossy().into_owned())
                .filter(|dir| !dir.is_empty())
        } else {
            None
        };
        let matched = match (&package_root, resolved_path.rfind('/')) {
            (Some(root), _) => stack_contains_path(&normalized_stack, root, true),
            (None, Some(slash)) if is_directory_entry(&resolved_path) => {
                stack_contains_path(&normalized_stack, &resolved_path[..slash], true)
            }
            _ => stack_contains_path(&normalized_stack, &resolved_path, false),
        };
        if !matched {
            continue;
        }
        let label = if is_package && !info.source.is_empty() {
            info.source.clone()
        } else {
            extension.path.clone()
        };
        if !matches.contains(&label) {
            matches.push(label);
        }
    }
    matches
}

fn now_iso() -> String {
    DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn record_crash(crash: CrashInput, path: &Path) -> Option<CrashRecord> {
    let record = CrashRecord {
        timestamp: now_iso(),
        version: AppConfig::default().version().to_owned(),
        kind: crash.kind.as_str().to_owned(),
        message: crash.message,
        stack: crash.stack,
        session_file: crash.session_file,
        cwd: crash.cwd,
        notified: None,
    };
    let object = json!({
        "timestamp": record.timestamp,
        "version": record.version,
        "kind": record.kind,
        "message": record.message,
        "stack": record.stack,
        "sessionFile": record.session_file,
        "cwd": record.cwd,
    });
    let Value::Object(object) = object else {
        return None;
    };
    let mut records = read_raw(path);
    records.push(object);
    let start = records.len().saturating_sub(MAX_CRASH_RECORDS);
    write_crash_log(&records[start..], path).ok()?;
    Some(record)
}

pub fn take_unnotified_crash(path: &Path, now_ms: Option<i64>) -> Option<CrashRecord> {
    let now_ms =
        now_ms.unwrap_or_else(|| DateTime::<Utc>::from(SystemTime::now()).timestamp_millis());
    let records = read_raw(path);
    let crash = records.iter().rev().find(|record| {
        !CrashRecord::is_notified(record)
            && record
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                .is_some_and(|stamp| now_ms - stamp.timestamp_millis() <= MAX_AGE_MS)
    })?;
    let crash = CrashRecord::from_object(crash)?;
    let updated: Vec<Map<String, Value>> = records
        .into_iter()
        .map(|mut record| {
            if !CrashRecord::is_notified(&record) {
                record.insert("notified".into(), Value::Bool(true));
            }
            record
        })
        .collect();
    let _ = write_crash_log(&updated, path);
    Some(crash)
}

pub fn clear_crash_log(path: &Path) {
    let _ = fs::remove_file(path);
}
