use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    config::get_sessions_dir,
    core::session_environment::{self, SessionEnvironment, SessionIdKind},
    utils::{
        json::stringify_compact,
        paths::{normalize_path, paths_equal, resolve_path},
        text::trim_js,
    },
};

use super::{CURRENT_SESSION_VERSION, FileEntry, SessionError, SessionResult, generate_id};

const SESSION_READ_BUFFER_SIZE: usize = 1024 * 1024;
const SESSION_HEADER_READ_BUFFER_SIZE: usize = 4096;
const MAX_SESSION_HEADER_SCAN_BYTES: u64 = 1024 * 1024;

pub(super) fn default_session_dir_path(
    environment: &SessionEnvironment,
    cwd: &Path,
) -> io::Result<PathBuf> {
    let cwd = resolve_path(cwd, environment)?;
    let sessions = resolve_path(&get_sessions_dir(environment)?, environment)?;
    let text = cwd.to_string_lossy();
    let safe = text
        .strip_prefix(['/', '\\'])
        .unwrap_or(&text)
        .replace(['/', '\\', ':'], "-");
    Ok(sessions.join(format!("--{safe}--")))
}

pub fn get_default_session_dir(
    environment: &SessionEnvironment,
    cwd: Option<&Path>,
) -> io::Result<PathBuf> {
    let dir = default_session_dir_path(environment, cwd.unwrap_or_else(|| environment.cwd()))?;
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub(super) fn normalize_input(
    path: &Path,
    environment: &SessionEnvironment,
) -> io::Result<PathBuf> {
    normalize_path(path, Some(environment.home_dir()), Some(environment.cwd()))
}

pub(super) fn discovery_dir(
    environment: &SessionEnvironment,
    cwd: &Path,
    custom_dir: Option<&Path>,
) -> io::Result<(PathBuf, bool)> {
    match custom_dir {
        Some(path) if !path.as_os_str().is_empty() => {
            let path = normalize_input(path, environment)?;
            let filter = !paths_equal(
                &path,
                &default_session_dir_path(environment, cwd)?,
                environment,
            );
            Ok((path, filter))
        }
        _ => Ok((get_default_session_dir(environment, Some(cwd))?, false)),
    }
}

pub(super) fn matches_cwd(
    header_cwd: &Value,
    cwd: &Path,
    environment: &SessionEnvironment,
) -> bool {
    header_cwd
        .as_str()
        .filter(|cwd| !cwd.is_empty())
        .is_some_and(|stored| paths_equal(Path::new(stored), cwd, environment))
}

pub(super) fn parse_line(line: &[u8]) -> Option<Value> {
    if line.iter().all(|byte| byte.is_ascii_whitespace()) || line.contains(&0) {
        return None;
    }
    let line = String::from_utf8_lossy(line);
    let entry: Value = crate::utils::json::parse_js(&line).ok()?;
    if entry.is_null() || entry == false || entry.as_f64() == Some(0.0) || entry == "" {
        return None;
    }
    Some(entry)
}

pub fn parse_session_entries(content: &str) -> Vec<FileEntry> {
    trim_js(content)
        .split('\n')
        .filter_map(|line| crate::utils::json::parse_js(line).ok().map(Arc::new))
        .collect()
}

pub fn migrate_session_entries(entries: &mut [FileEntry]) -> SessionResult<bool> {
    migrate_session_entries_with(entries, || {
        session_environment::system_session_id(SessionIdKind::Entry)
    })
}

pub(super) fn migrate_session_entries_with(
    entries: &mut [FileEntry],
    next_id: impl Fn() -> Uuid,
) -> SessionResult<bool> {
    let version = entries
        .iter()
        .find(|entry| entry["type"] == "session")
        .and_then(|entry| entry["version"].as_f64())
        .unwrap_or(1.0);
    if version >= f64::from(CURRENT_SESSION_VERSION) {
        return Ok(false);
    }
    if version < 2.0 {
        let mut previous = None;
        let mut ids = HashSet::new();
        for index in 0..entries.len() {
            if entries[index]["type"] == "session" {
                Arc::make_mut(&mut entries[index])["version"] = json!(2);
                continue;
            }
            let id = generate_id(&next_id, |id| ids.contains(id))?;
            ids.insert(id.clone());
            let entry = Arc::make_mut(&mut entries[index]);
            if let Some(fields) = entry.as_object_mut() {
                fields.insert("id".into(), json!(id));
                fields.insert("parentId".into(), json!(previous));
            }
            previous = Some(id);
            if entry["type"] == "compaction" && entry["firstKeptEntryIndex"].is_number() {
                let target = entry["firstKeptEntryIndex"]
                    .as_f64()
                    .filter(|i| *i >= 0.0 && i.fract() == 0.0)
                    .map(|i| i as u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .and_then(|i| entries.get(i))
                    .filter(|target| target["type"] != "session");
                let target_exists = target.is_some();
                let target_id = target.and_then(|target| target.get("id")).cloned();
                if let Some(fields) = Arc::make_mut(&mut entries[index]).as_object_mut() {
                    if let Some(id) = target_id {
                        fields.insert("firstKeptEntryId".into(), id);
                    } else if target_exists {
                        fields.shift_remove("firstKeptEntryId");
                    }
                    fields.shift_remove("firstKeptEntryIndex");
                }
            }
        }
    }
    for entry in entries {
        if entry["type"] == "session" {
            Arc::make_mut(entry)["version"] = json!(CURRENT_SESSION_VERSION);
        } else if entry["type"] == "message" && entry["message"]["role"] == "hookMessage" {
            Arc::make_mut(entry)["message"]["role"] = json!("custom");
        }
    }
    Ok(true)
}

pub fn load_entries_from_file(
    environment: &SessionEnvironment,
    path: &Path,
) -> SessionResult<Vec<FileEntry>> {
    load_file(&normalize_input(path, environment)?)
}

pub(super) fn load_file(path: &Path) -> SessionResult<Vec<FileEntry>> {
    let (entries, unterminated) = read_file(path)?;
    if unterminated {
        repair_missing_newline(path)?;
    }
    Ok(entries)
}

pub(super) fn read_file(path: &Path) -> SessionResult<(Vec<FileEntry>, bool)> {
    let mut reader = match File::open(path) {
        Ok(file) => BufReader::with_capacity(SESSION_READ_BUFFER_SIZE, file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((vec![], false)),
        Err(error) => return Err(error.into()),
    };
    let mut entries = Vec::new();
    let mut bytes = Vec::new();
    let mut unterminated = false;
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        unterminated = bytes.last() != Some(&b'\n');
        if let Some(entry) = parse_line(&bytes) {
            entries.push(Arc::new(entry));
        }
    }
    if !entries.first().is_some_and(|entry| is_header(entry)) {
        return Ok((vec![], false));
    }
    Ok((entries, unterminated))
}

pub(super) fn repair_missing_newline(path: &Path) -> io::Result<()> {
    OpenOptions::new().append(true).open(path)?.write_all(b"\n")
}

fn is_header(entry: &Value) -> bool {
    entry["type"] == "session" && entry["id"].is_string()
}

pub(super) fn read_header(path: &Path) -> SessionResult<Option<FileEntry>> {
    let mut reader = BufReader::with_capacity(
        SESSION_HEADER_READ_BUFFER_SIZE,
        File::open(path)?.take(MAX_SESSION_HEADER_SCAN_BYTES),
    );
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let read = reader.read_until(b'\n', &mut bytes)?;
        if (read == 0 || bytes.last() != Some(&b'\n')) && reader.get_ref().limit() == 0 {
            let mut probe = [0];
            if reader.get_mut().get_mut().read(&mut probe)? != 0 {
                return Err(SessionError::HeaderScanLimit(path.to_owned()));
            }
        }
        if let Some(entry) = parse_line(&bytes) {
            return Ok(is_header(&entry).then(|| Arc::new(entry)));
        }
        if read == 0 || bytes.last() != Some(&b'\n') {
            return Ok(None);
        }
    }
}

pub(super) fn jsonl_paths(dir: &Path) -> io::Result<Vec<PathBuf>> {
    fs::read_dir(dir)?
        .filter_map(|entry| {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => return Some(Err(error)),
            };
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".jsonl"))
                .then(|| Ok(entry.path()))
        })
        .collect()
}

pub fn find_most_recent_session(
    environment: &SessionEnvironment,
    session_dir: &Path,
    cwd: Option<&Path>,
) -> SessionResult<Option<PathBuf>> {
    let dir = normalize_input(session_dir, environment)?;
    let cwd = cwd.map(|cwd| resolve_path(cwd, environment)).transpose()?;
    Ok(most_recent(&dir, cwd.as_deref(), environment))
}

pub(super) fn most_recent(
    dir: &Path,
    cwd: Option<&Path>,
    environment: &SessionEnvironment,
) -> Option<PathBuf> {
    let mut files: Vec<_> = jsonl_paths(dir)
        .ok()?
        .into_iter()
        .map(|file| {
            let modified = fs::metadata(&file)?.modified()?;
            Ok::<_, io::Error>((file, modified))
        })
        .collect::<io::Result<_>>()
        .ok()?;
    files.sort_by(|(_, a), (_, b)| b.cmp(a));
    files.into_iter().find_map(|(path, _)| {
        let header = read_header(&path).ok()??;
        cwd.is_none_or(|cwd| matches_cwd(&header["cwd"], cwd, environment))
            .then_some(path)
    })
}

pub(super) fn write_entries(
    path: &Path,
    entries: &[FileEntry],
    exclusive: bool,
) -> SessionResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.write(true);
    if exclusive {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    let mut file = options.open(path)?;
    for entry in entries {
        write_entry(&mut file, entry)?;
    }
    Ok(())
}

pub(super) fn append_to_file(path: &Path, entry: &Value) -> SessionResult<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    write_entry(&mut file, entry)
}

fn write_entry(file: &mut File, entry: &Value) -> SessionResult<()> {
    let mut line = stringify_compact(entry)?;
    line.push('\n');
    file.write_all(line.as_bytes())?;
    Ok(())
}
