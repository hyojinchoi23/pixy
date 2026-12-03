use std::{
    fs::{self, File, Metadata},
    future::Future,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use futures::{StreamExt, stream};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    config::get_sessions_dir,
    core::{
        messages::{content_text, timestamp_ms},
        session_environment::SessionEnvironment,
    },
    utils::paths::resolve_path,
};

use super::file::parse_line;
use super::{
    SessionError, SessionManager, SessionResult, discovery_dir, jsonl_paths, matches_cwd,
    normalize_input, session_name,
};

const MAX_CONCURRENT_INFO_LOADS: usize = 10;
const MAX_CONCURRENT_DISCOVERY_LOADS: usize = 64;
const CURRENT_LIST_PUBLISH_INTERVAL: usize = 10;
const ALL_LIST_PUBLISH_INTERVAL: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    pub path: PathBuf,
    pub id: String,
    pub cwd: PathBuf,
    pub name: Option<String>,
    pub parent_session_path: Option<PathBuf>,
    pub created: Option<i64>,
    pub modified: i64,
    pub message_count: usize,
    pub first_message: String,
    pub all_messages_text: String,
}

pub type SessionListProgress<'a> = dyn FnMut(usize, usize, Option<&[SessionInfo]>) + Send + 'a;

struct Candidate {
    path: PathBuf,
    stats: Option<Metadata>,
}

impl SessionManager {
    pub async fn list(
        environment: &SessionEnvironment,
        directory: Option<&Path>,
        progress: Option<&mut SessionListProgress<'_>>,
        signal: Option<&CancellationToken>,
    ) -> SessionResult<Vec<SessionInfo>> {
        let cwd = resolve_path(environment.cwd(), environment)?;
        let (dir, filter) = discovery_dir(environment, &cwd, directory)?;
        let include = |session: &SessionInfo| {
            !filter
                || matches_cwd(
                    &Value::String(session.cwd.to_string_lossy().into()),
                    &cwd,
                    environment,
                )
        };
        let candidates = from_directory(dir, signal).await?;
        load_infos(candidates, progress, signal, include, false).await
    }

    pub async fn list_all(
        environment: &SessionEnvironment,
        directory: Option<&Path>,
        progress: Option<&mut SessionListProgress<'_>>,
        signal: Option<&CancellationToken>,
    ) -> SessionResult<Vec<SessionInfo>> {
        check_cancelled(signal)?;
        if let Some(directory) = directory.filter(|path| !path.as_os_str().is_empty()) {
            let candidates =
                from_directory(normalize_input(directory, environment)?, signal).await?;
            return load_infos(candidates, progress, signal, |_| true, false).await;
        }

        let dir = normalize_input(&get_sessions_dir(environment)?, environment)?;
        let dirs = wait_for_listing(
            tokio::task::spawn_blocking(move || child_dirs(&dir)),
            signal,
        )
        .await?
        .unwrap_or_default();
        check_cancelled(signal)?;
        let dir_files = stream::iter(dirs.into_iter().map(|dir| async move {
            tokio::task::spawn_blocking(move || jsonl_paths(&dir).unwrap_or_default())
                .await
                .unwrap_or_default()
        }))
        .buffered(MAX_CONCURRENT_DISCOVERY_LOADS)
        .collect::<Vec<_>>();
        let dir_files = wait_for_listing(dir_files, signal).await?;
        let candidates = stream::iter(dir_files.into_iter().flatten().map(|path| async move {
            let stat_path = path.clone();
            let stats = tokio::task::spawn_blocking(move || fs::metadata(stat_path).ok())
                .await
                .unwrap_or_default();
            Candidate { path, stats }
        }))
        .buffered(MAX_CONCURRENT_DISCOVERY_LOADS)
        .collect::<Vec<_>>();
        let mut candidates = wait_for_listing(candidates, signal).await?;
        candidates.sort_by(|left, right| {
            let mtime = |candidate: &Candidate| {
                candidate
                    .stats
                    .as_ref()
                    .and_then(|stats| stats.modified().ok())
            };
            mtime(right)
                .cmp(&mtime(left))
                .then_with(|| right.path.file_name().cmp(&left.path.file_name()))
        });
        load_infos(candidates, progress, signal, |_| true, true).await
    }
}

fn check_cancelled(signal: Option<&CancellationToken>) -> SessionResult<()> {
    if signal.is_some_and(CancellationToken::is_cancelled) {
        return Err(SessionError::Aborted);
    }
    Ok(())
}

async fn wait_for_listing<T>(
    task: impl Future<Output = T>,
    signal: Option<&CancellationToken>,
) -> SessionResult<T> {
    if let Some(signal) = signal {
        tokio::select! {
            biased;
            () = signal.cancelled() => Err(SessionError::Aborted),
            result = task => Ok(result),
        }
    } else {
        Ok(task.await)
    }
}

fn child_dirs(path: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(path) else {
        return vec![];
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            (kind.is_dir() || kind.is_symlink()).then(|| entry.path())
        })
        .collect()
}

async fn from_directory(
    dir: PathBuf,
    signal: Option<&CancellationToken>,
) -> SessionResult<Vec<Candidate>> {
    check_cancelled(signal)?;
    let task = tokio::task::spawn_blocking(move || jsonl_paths(&dir).unwrap_or_default());
    let mut files = wait_for_listing(task, signal).await?.unwrap_or_default();
    check_cancelled(signal)?;
    files.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
    Ok(files
        .into_iter()
        .map(|path| Candidate { path, stats: None })
        .collect())
}

async fn load_infos(
    candidates: Vec<Candidate>,
    mut progress: Option<&mut SessionListProgress<'_>>,
    signal: Option<&CancellationToken>,
    include: impl Fn(&SessionInfo) -> bool,
    all_dirs: bool,
) -> SessionResult<Vec<SessionInfo>> {
    check_cancelled(signal)?;
    let total = candidates.len();
    let mut results = vec![None; total];
    let mut pending = stream::iter(candidates.into_iter().enumerate().map(
        |(index, candidate)| async move {
            let token = signal.cloned();
            let loaded = tokio::task::spawn_blocking(move || {
                build_info(candidate, token.as_ref()).ok().flatten()
            })
            .await
            .unwrap_or_default();
            (index, loaded)
        },
    ))
    .buffer_unordered(MAX_CONCURRENT_INFO_LOADS);
    let mut loaded = 0;
    let mut first_loaded = false;
    let mut completion_order = Vec::new();
    while let Some((index, result)) = wait_for_listing(pending.next(), signal).await? {
        check_cancelled(signal)?;
        loaded += 1;
        first_loaded |= index == 0;
        results[index] = result.filter(&include);
        if let Some(callback) = progress.as_deref_mut() {
            if results[index].is_some() {
                completion_order.push(index);
            }
            let publish = if all_dirs {
                first_loaded
                    && (index == 0 || loaded % ALL_LIST_PUBLISH_INTERVAL == 0 || loaded == total)
            } else {
                loaded == 1 || loaded % CURRENT_LIST_PUBLISH_INTERVAL == 0 || loaded == total
            };
            let partial = publish.then(|| {
                sorted(
                    completion_order
                        .iter()
                        .filter_map(|&index| results[index].clone())
                        .collect(),
                )
            });
            callback(loaded, total, partial.as_deref());
        }
    }
    check_cancelled(signal)?;
    Ok(sorted(results.into_iter().flatten().collect()))
}

fn sorted(mut sessions: Vec<SessionInfo>) -> Vec<SessionInfo> {
    sessions.sort_by_key(|session| std::cmp::Reverse(session.modified));
    sessions
}

fn build_info(
    candidate: Candidate,
    signal: Option<&CancellationToken>,
) -> io::Result<Option<SessionInfo>> {
    let Candidate { path, stats } = candidate;
    let stats = stats.map_or_else(|| fs::metadata(&path), Ok)?;
    let mut reader = BufReader::new(File::open(&path)?);
    let mut line = Vec::new();
    let mut header: Option<Value> = None;
    let mut name = None;
    let mut count = 0;
    let mut last_activity = 0;
    let mut messages = Vec::new();
    let mut first_message: Option<String> = None;
    loop {
        if signal.is_some_and(CancellationToken::is_cancelled) {
            return Ok(None);
        }
        line.clear();
        if read_listing_line(&mut reader, &mut line)? == 0 {
            break;
        }
        let Some(entry) = parse_line(&line) else {
            continue;
        };
        if header.is_none() {
            if entry["type"] != "session" {
                return Ok(None);
            }
            header = Some(entry);
            continue;
        }
        if entry["type"] == "session_info" {
            name = session_name(&entry).map(str::to_owned);
        }
        if entry["type"] != "message" {
            continue;
        }
        count += 1;
        let message = &entry["message"];
        if message.get("content").is_none()
            || !matches!(message["role"].as_str(), Some("user" | "assistant"))
        {
            continue;
        }
        let time = message["timestamp"]
            .as_f64()
            .map(|value| value as i64)
            .or_else(|| entry["timestamp"].as_str().and_then(timestamp_ms));
        last_activity = last_activity.max(time.unwrap_or_default());
        let content = &message["content"];
        if !content.is_string() && !content.is_array() {
            return Ok(None);
        }
        let text = content_text(content, " ");
        if !text.is_empty() {
            if first_message.is_none() && message["role"] == "user" {
                first_message = Some(text.clone());
            }
            messages.push(text);
        }
    }

    Ok(header.map(|header| {
        let created = header["timestamp"].as_str().and_then(timestamp_ms);
        let modified = if last_activity > 0 {
            last_activity
        } else {
            created.unwrap_or_else(|| {
                stats
                    .modified()
                    .ok()
                    .map(|time| DateTime::<Utc>::from(time).timestamp_millis())
                    .unwrap_or_default()
            })
        };
        SessionInfo {
            path,
            id: header["id"].as_str().unwrap_or_default().into(),
            cwd: PathBuf::from(header["cwd"].as_str().unwrap_or_default()),
            name,
            parent_session_path: header["parentSession"].as_str().map(PathBuf::from),
            created,
            modified,
            message_count: count,
            first_message: first_message.unwrap_or_else(|| "(no messages)".into()),
            all_messages_text: messages.join(" "),
        }
    }))
}

fn read_listing_line(reader: &mut impl BufRead, output: &mut Vec<u8>) -> io::Result<usize> {
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Ok(output.len());
        }
        if let Some(end) = bytes.iter().position(|byte| matches!(byte, b'\r' | b'\n')) {
            let is_cr = bytes[end] == b'\r';
            output.extend_from_slice(&bytes[..=end]);
            reader.consume(end + 1);
            if is_cr && reader.fill_buf()?.first() == Some(&b'\n') {
                reader.consume(1);
            }
            return Ok(output.len());
        }
        let length = bytes.len();
        output.extend_from_slice(bytes);
        reader.consume(length);
    }
}
