use thiserror::Error;

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
#[error(
    "Session id must be non-empty, contain only alphanumeric characters, '-', '_', and '.', and start and end with an alphanumeric character"
)]
pub struct InvalidSessionId;

pub fn assert_valid_session_id(id: &str) -> Result<(), InvalidSessionId> {
    let bytes = id.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        Ok(())
    } else {
        Err(InvalidSessionId)
    }
}

mod context;
mod file;
mod listing;

pub use context::{
    ContextLeaf, ProjectedSessionEntry, SessionContext, SessionModel, SessionProjection,
    build_context_entries, build_session_context, build_session_projection,
    get_latest_compaction_entry, project_context_entry, session_entry_to_context_messages,
};
pub use file::{
    find_most_recent_session, get_default_session_dir, load_entries_from_file,
    migrate_session_entries, parse_session_entries,
};
pub use listing::{SessionInfo, SessionListProgress};

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::{DateTime, SecondsFormat, Utc};
use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_ai::types::Usage;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::utils::{
    paths::{paths_equal, resolve_path},
    text::trim_js,
};

use super::{
    host_context::host_context_snapshot,
    messages::{AgentMessage, current_system_message, nonempty, timestamp_ms},
    session_environment::{SessionEnvironment, SessionIdKind, system_session_time},
};

use context::{compact_path, follow_path, project_path, validate_context_edit};
use file::{
    append_to_file, default_session_dir_path, discovery_dir, jsonl_paths, load_file, matches_cwd,
    migrate_session_entries_with, most_recent, normalize_input, read_file, read_header,
    repair_missing_newline, write_entries,
};

pub const CURRENT_SESSION_VERSION: u32 = 3;

pub type FileEntry = Arc<Value>;
pub type SessionEntry = FileEntry;
pub type SessionHeader = FileEntry;
pub type SessionResult<T> = Result<T, SessionError>;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error(transparent)]
    InvalidId(#[from] InvalidSessionId),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Session file is not a valid {app} session: {}", path.display())]
    InvalidFile { app: String, path: PathBuf },
    #[error("Cannot fork: source session file is empty or invalid: {}", .0.display())]
    InvalidForkSource(PathBuf),
    #[error("Session header exceeds 1048576-byte scan limit: {}", .0.display())]
    HeaderScanLimit(PathBuf),
    #[error("Entry {0} not found")]
    EntryNotFound(String),
    #[error("Could not generate a unique session entry ID")]
    EntryIdExhausted,
    #[error("Entry {0} is not on the active branch")]
    EntryNotOnBranch(String),
    #[error("Entry {0} does not contribute editable model content")]
    EntryNotEditable(String),
    #[error("Context edit replacement must be null or contain string/array content")]
    InvalidReplacement,
    #[error("Operation aborted")]
    Aborted,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NewSessionOptions {
    pub id: Option<String>,
    pub parent_session: Option<PathBuf>,
}

#[derive(Debug)]
pub struct SessionTreeNode {
    pub entry: SessionEntry,
    pub children: Vec<SessionTreeNode>,
    pub label: Option<String>,
    pub label_timestamp: Option<String>,
}

impl Drop for SessionTreeNode {
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.children);
        while let Some(mut node) = pending.pop() {
            pending.append(&mut node.children);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SummaryMetadata {
    pub details: Option<Value>,
    pub from_hook: Option<bool>,
    pub usage: Option<Usage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppendParent<'a> {
    Current,
    Root,
    Entry(&'a str),
}

pub type SharedSession = Arc<parking_lot::Mutex<Box<dyn SessionStorage>>>;

pub fn share_session(storage: impl SessionStorage + 'static) -> SharedSession {
    Arc::new(parking_lot::Mutex::new(Box::new(storage)))
}

pub trait SessionStorage: Send {
    fn set_session_file(&mut self, path: &Path) -> SessionResult<()>;
    fn new_session(&mut self, options: NewSessionOptions) -> SessionResult<Option<PathBuf>>;
    fn is_persisted(&self) -> bool;
    fn get_cwd(&self) -> &Path;
    fn get_session_dir(&self) -> &Path;
    fn get_custom_session_dir(&self) -> Option<&Path>;
    fn get_session_id(&self) -> &str;
    fn get_session_file(&self) -> Option<&Path>;
    fn get_leaf_id(&self) -> Option<&str>;
    fn get_entry(&self, id: &str) -> Option<&SessionEntry>;
    fn get_label(&self, id: &str) -> Option<&str>;
    fn get_header(&self) -> Option<&SessionHeader>;
    fn get_entries(&self) -> Vec<SessionEntry>;
    fn get_tree(&self) -> Vec<SessionTreeNode>;
    fn get_entry_count(&self) -> usize;
    fn session_time(&self) -> DateTime<Utc> {
        system_session_time()
    }
    fn branch(&mut self, from_id: &str) -> SessionResult<()>;
    fn reset_leaf(&mut self);
    fn create_branched_session(&mut self, leaf_id: &str) -> SessionResult<Option<PathBuf>>;

    fn append_record(
        &mut self,
        kind: &str,
        fields: Map<String, Value>,
        parent: AppendParent<'_>,
    ) -> SessionResult<SessionEntry>;

    fn uses_default_session_dir(&self) -> bool {
        self.get_custom_session_dir().is_none()
    }

    fn append_message(&mut self, message: AgentMessage) -> SessionResult<String> {
        self.append_record(
            "message",
            fields([("message", message.into_value())]),
            AppendParent::Current,
        )
        .map(entry_id)
    }

    fn append_thinking_level_change(&mut self, level: &str) -> SessionResult<String> {
        self.append_record(
            "thinking_level_change",
            fields([("thinkingLevel", json!(level))]),
            AppendParent::Current,
        )
        .map(entry_id)
    }

    fn append_model_change(&mut self, provider: &str, model_id: &str) -> SessionResult<String> {
        self.append_record(
            "model_change",
            fields([("provider", json!(provider)), ("modelId", json!(model_id))]),
            AppendParent::Current,
        )
        .map(entry_id)
    }

    fn append_usage(
        &mut self,
        kind: &str,
        provider: &str,
        model: &str,
        usage: &Usage,
        note: Option<&str>,
    ) -> SessionResult<SessionEntry> {
        let mut data = fields([
            ("kind", json!(kind)),
            ("provider", json!(provider)),
            ("model", json!(model)),
            ("usage", serde_json::to_value(usage)?),
        ]);
        insert_option(
            &mut data,
            "note",
            note.filter(|note| !note.is_empty()).map(|note| json!(note)),
        );
        self.append_record("usage", data, AppendParent::Current)
    }

    fn append_compaction(
        &mut self,
        summary: &str,
        first_kept: Option<&str>,
        tokens_before: u64,
        metadata: SummaryMetadata,
    ) -> SessionResult<String> {
        let mut data = fields([
            ("summary", json!(summary)),
            ("firstKeptEntryId", json!(first_kept)),
            ("tokensBefore", json!(tokens_before)),
        ]);
        insert_summary(&mut data, metadata)?;
        let messages = self.build_session_projection().messages;
        insert_option(
            &mut data,
            "systemMessage",
            current_system_message(&messages),
        );
        insert_option(&mut data, "hostContext", host_context_snapshot(&messages));
        self.append_record("compaction", data, AppendParent::Current)
            .map(entry_id)
    }

    fn append_custom_entry(
        &mut self,
        custom_type: &str,
        data: Option<Value>,
    ) -> SessionResult<String> {
        let mut record = fields([("customType", json!(custom_type))]);
        insert_option(&mut record, "data", data);
        self.append_record("custom", record, AppendParent::Current)
            .map(entry_id)
    }

    fn append_session_info(&mut self, name: &str) -> SessionResult<String> {
        let mut sanitized = String::with_capacity(name.len());
        let mut in_newline = false;
        for ch in name.chars() {
            if matches!(ch, '\r' | '\n') {
                if !in_newline {
                    sanitized.push(' ');
                }
                in_newline = true;
            } else {
                sanitized.push(ch);
                in_newline = false;
            }
        }
        self.append_record(
            "session_info",
            fields([("name", json!(trim_js(&sanitized)))]),
            AppendParent::Current,
        )
        .map(entry_id)
    }

    fn get_session_name(&self) -> Option<String> {
        self.get_entries()
            .iter()
            .rev()
            .find(|entry| entry["type"] == "session_info")
            .and_then(|entry| session_name(entry).map(str::to_owned))
    }

    fn append_custom_message_entry(
        &mut self,
        custom_type: &str,
        content: Value,
        display: bool,
        details: Option<Value>,
    ) -> SessionResult<String> {
        let mut data = fields([
            ("customType", json!(custom_type)),
            ("content", content),
            ("display", json!(display)),
        ]);
        insert_option(&mut data, "details", details);
        self.append_record("custom_message", data, AppendParent::Current)
            .map(entry_id)
    }

    fn append_context_edit(
        &mut self,
        target_id: &str,
        replacement: Value,
    ) -> SessionResult<String> {
        let replacement = validate_context_edit(
            target_id,
            replacement,
            self.get_entry(target_id),
            &self.get_branch(None),
        )?;
        self.append_record(
            "context_edit",
            fields([("targetId", json!(target_id)), ("replacement", replacement)]),
            AppendParent::Current,
        )
        .map(entry_id)
    }

    fn get_leaf_entry(&self) -> Option<&SessionEntry> {
        self.get_leaf_id().and_then(|id| self.get_entry(id))
    }

    fn get_children(&self, parent_id: &str) -> Vec<SessionEntry> {
        self.get_entries()
            .into_iter()
            .filter(|entry| entry["parentId"] == parent_id)
            .collect()
    }

    fn append_label_change(&mut self, target: &str, label: Option<&str>) -> SessionResult<String> {
        if self.get_entry(target).is_none() {
            return Err(SessionError::EntryNotFound(target.into()));
        }
        let mut data = fields([("targetId", json!(target))]);
        insert_option(&mut data, "label", label.map(|label| json!(label)));
        self.append_record("label", data, AppendParent::Current)
            .map(entry_id)
    }

    fn get_branch(&self, from_id: Option<&str>) -> Vec<SessionEntry> {
        let start = from_id
            .or_else(|| self.get_leaf_id())
            .and_then(|id| self.get_entry(id));
        follow_path(start, |id| self.get_entry(id))
    }

    fn build_context_entries(&self) -> Vec<SessionEntry> {
        compact_path(self.get_branch(None))
    }

    fn build_session_projection(&self) -> SessionProjection {
        project_path(self.get_branch(None))
    }

    fn build_session_context(&self) -> SessionContext {
        self.build_session_projection().into()
    }

    fn branch_with_summary(
        &mut self,
        branch_from_id: Option<&str>,
        summary: &str,
        metadata: SummaryMetadata,
    ) -> SessionResult<String> {
        let mut data = fields([
            ("fromId", json!(self.get_leaf_id().unwrap_or("root"))),
            ("summary", json!(summary)),
        ]);
        insert_summary(&mut data, metadata)?;
        let parent = branch_from_id.map_or(AppendParent::Root, AppendParent::Entry);
        self.append_record("branch_summary", data, parent)
            .map(entry_id)
    }
}

#[derive(Default)]
pub struct DefaultSessionStorage;

pub enum SessionSource<'a> {
    Memory {
        options: NewSessionOptions,
        entries: Vec<FileEntry>,
    },
    Create {
        directory: Option<&'a Path>,
        options: NewSessionOptions,
    },
    Open {
        path: &'a Path,
        directory: Option<&'a Path>,
        cwd_override: Option<&'a Path>,
    },
    ContinueRecent {
        directory: Option<&'a Path>,
    },
    Fork {
        path: &'a Path,
        directory: Option<&'a Path>,
        options: NewSessionOptions,
    },
}

pub trait SessionStorageFactory: Send + Sync {
    fn open_session(
        &self,
        environment: &SessionEnvironment,
        source: SessionSource<'_>,
    ) -> SessionResult<Box<dyn SessionStorage>>;
    fn find_by_id(
        &self,
        environment: &SessionEnvironment,
        id: &str,
        directory: Option<&Path>,
    ) -> SessionResult<Option<PathBuf>>;
    fn list<'a>(
        &'a self,
        environment: &'a SessionEnvironment,
        directory: Option<&'a Path>,
        scope: SessionListScope,
        progress: Option<&'a mut SessionListProgress<'a>>,
        signal: Option<&'a CancellationToken>,
    ) -> BoxFuture<'a, SessionResult<Vec<SessionInfo>>>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionListScope {
    CurrentCwd,
    All,
}

impl SessionStorageFactory for DefaultSessionStorage {
    fn open_session(
        &self,
        environment: &SessionEnvironment,
        source: SessionSource<'_>,
    ) -> SessionResult<Box<dyn SessionStorage>> {
        let session = match source {
            SessionSource::Memory { options, entries } => {
                SessionManager::in_memory(environment, options, entries)
            }
            SessionSource::Create { directory, options } => {
                SessionManager::create(environment, directory, options)
            }
            SessionSource::Open {
                path,
                directory,
                cwd_override,
            } => SessionManager::open(environment, path, directory, cwd_override),
            SessionSource::ContinueRecent { directory } => {
                SessionManager::continue_recent(environment, directory)
            }
            SessionSource::Fork {
                path,
                directory,
                options,
            } => SessionManager::fork_from(environment, path, directory, options),
        }?;
        Ok(Box::new(session))
    }

    fn find_by_id(
        &self,
        environment: &SessionEnvironment,
        id: &str,
        directory: Option<&Path>,
    ) -> SessionResult<Option<PathBuf>> {
        SessionManager::find_by_id(environment, id, directory)
    }

    fn list<'a>(
        &'a self,
        environment: &'a SessionEnvironment,
        directory: Option<&'a Path>,
        scope: SessionListScope,
        progress: Option<&'a mut SessionListProgress<'a>>,
        signal: Option<&'a CancellationToken>,
    ) -> BoxFuture<'a, SessionResult<Vec<SessionInfo>>> {
        Box::pin(async move {
            match scope {
                SessionListScope::CurrentCwd => {
                    SessionManager::list(environment, directory, progress, signal).await
                }
                SessionListScope::All => {
                    SessionManager::list_all(environment, directory, progress, signal).await
                }
            }
        })
    }
}

pub struct SessionManager {
    environment: SessionEnvironment,
    cwd: PathBuf,
    session_file: Option<PathBuf>,
    session_dir: PathBuf,
    custom_dir: Option<PathBuf>,
    persist: bool,
    state: SessionState,
}

#[derive(Default)]
struct SessionState {
    id: String,
    leaf: Option<String>,
    entries: Vec<FileEntry>,
    by_id: IndexMap<String, usize>,
    labels: IndexMap<String, (String, String)>,
    flushed: bool,
    has_conversation: bool,
}

impl SessionState {
    fn from_entries(entries: Vec<FileEntry>, flushed: bool) -> Self {
        let id = entries
            .iter()
            .find(|entry| entry["type"] == "session")
            .and_then(|header| header["id"].as_str())
            .unwrap_or_default()
            .to_owned();
        let mut state = Self {
            id,
            entries,
            flushed,
            ..Self::default()
        };
        for index in 0..state.entries.len() {
            state.index_entry(index);
        }
        state
    }

    fn index_entry(&mut self, index: usize) {
        let entry = &self.entries[index];
        if entry["type"] == "session" {
            return;
        }
        self.leaf = entry["id"].as_str().map(str::to_owned);
        if let Some(id) = &self.leaf {
            self.by_id.insert(id.clone(), index);
        }
        self.has_conversation |= is_conversation(entry);
        if entry["type"] == "label"
            && let Some(target) = entry["targetId"].as_str()
        {
            if let Some(label) = nonempty(&entry["label"]) {
                let timestamp = entry["timestamp"].as_str().unwrap_or_default();
                self.labels
                    .insert(target.to_owned(), (label.to_owned(), timestamp.to_owned()));
            } else {
                self.labels.shift_remove(target);
            }
        }
    }
}

impl SessionManager {
    fn blank(
        environment: &SessionEnvironment,
        cwd: &Path,
        custom_dir: Option<&Path>,
        persist: bool,
    ) -> SessionResult<Self> {
        let cwd = resolve_path(cwd, environment)?;
        let default_dir = default_session_dir_path(environment, &cwd)?;
        let custom_dir = custom_dir
            .filter(|dir| {
                !dir.as_os_str().is_empty() && !paths_equal(dir, &default_dir, environment)
            })
            .map(|dir| normalize_input(dir, environment))
            .transpose()?;
        let session_dir = if persist {
            custom_dir.as_ref().unwrap_or(&default_dir).clone()
        } else {
            PathBuf::new()
        };
        Ok(Self {
            environment: environment.clone(),
            cwd,
            session_file: None,
            session_dir,
            custom_dir,
            persist,
            state: SessionState::default(),
        })
    }

    pub fn create(
        environment: &SessionEnvironment,
        directory: Option<&Path>,
        options: NewSessionOptions,
    ) -> SessionResult<Self> {
        let mut session = Self::blank(environment, environment.cwd(), directory, true)?;
        session.new_session(options)?;
        Ok(session)
    }

    pub fn in_memory(
        environment: &SessionEnvironment,
        options: NewSessionOptions,
        mut entries: Vec<FileEntry>,
    ) -> SessionResult<Self> {
        let mut session = Self::blank(environment, environment.cwd(), None, false)?;
        if entries.iter().any(|entry| entry["type"] == "session") {
            migrate_session_entries_with(&mut entries, || {
                environment.session_id(SessionIdKind::Entry)
            })?;
        } else {
            session.new_session(options)?;
            entries.splice(..0, session.state.entries.drain(..));
        }
        session.state = SessionState::from_entries(entries, false);
        Ok(session)
    }

    pub fn open(
        environment: &SessionEnvironment,
        path: &Path,
        directory: Option<&Path>,
        override_cwd: Option<&Path>,
    ) -> SessionResult<Self> {
        let path = resolve_path(path, environment)?;
        let mut preloaded = None;
        let mut stored_cwd = None;
        if override_cwd.is_none() && path.exists() {
            let header = match read_header(&path) {
                Ok(header) => header,
                Err(SessionError::HeaderScanLimit(_)) => {
                    let loaded = read_file(&path)?;
                    let header = loaded.0.first().cloned();
                    preloaded = Some(loaded);
                    header
                }
                Err(error) => return Err(error),
            };
            stored_cwd = header
                .as_ref()
                .and_then(|header| header["cwd"].as_str())
                .map(PathBuf::from);
        }
        let cwd = override_cwd
            .or(stored_cwd.as_deref())
            .unwrap_or_else(|| environment.cwd());
        let mut session = Self::blank(environment, cwd, directory, true)?;
        session.load_session_file(path, preloaded)?;
        Ok(session)
    }

    pub fn continue_recent(
        environment: &SessionEnvironment,
        directory: Option<&Path>,
    ) -> SessionResult<Self> {
        let cwd = resolve_path(environment.cwd(), environment)?;
        let (dir, filter) = discovery_dir(environment, &cwd, directory)?;
        let mut session = Self::blank(environment, &cwd, directory, true)?;
        if let Some(file) = most_recent(&dir, filter.then_some(cwd.as_path()), environment) {
            session.load_session_file(resolve_path(&file, environment)?, None)?;
        } else {
            session.new_session(NewSessionOptions::default())?;
        }
        Ok(session)
    }

    pub fn fork_from(
        environment: &SessionEnvironment,
        source: &Path,
        directory: Option<&Path>,
        options: NewSessionOptions,
    ) -> SessionResult<Self> {
        let source = resolve_path(source, environment)?;
        let mut entries = load_file(&source)?;
        if entries.is_empty() {
            return Err(SessionError::InvalidForkSource(source));
        }
        let (dir, _) = discovery_dir(environment, environment.cwd(), directory)?;
        fs::create_dir_all(&dir)?;
        let mut session = Self::blank(environment, environment.cwd(), directory, true)?;
        session.new_session(NewSessionOptions {
            parent_session: Some(source),
            ..options
        })?;
        entries.retain(|entry| entry["type"] != "session");
        session.state.entries.append(&mut entries);
        let path = dir.join(session_file_name(&session.state.entries[0]));
        write_entries(&path, &session.state.entries, true)?;
        session.state = SessionState::from_entries(session.state.entries, true);
        session.session_file = Some(path);
        Ok(session)
    }

    pub fn find_by_id(
        environment: &SessionEnvironment,
        id: &str,
        directory: Option<&Path>,
    ) -> SessionResult<Option<PathBuf>> {
        let cwd = resolve_path(environment.cwd(), environment)?;
        let (dir, filter) = discovery_dir(environment, &cwd, directory)?;
        let found = jsonl_paths(&dir)
            .unwrap_or_default()
            .into_iter()
            .find(|file| {
                read_header(file).ok().flatten().is_some_and(|header| {
                    header["id"] == id
                        && (!filter || matches_cwd(&header["cwd"], &cwd, environment))
                })
            });
        Ok(found)
    }

    fn load_session_file(
        &mut self,
        path: PathBuf,
        preloaded: Option<(Vec<FileEntry>, bool)>,
    ) -> SessionResult<()> {
        match fs::metadata(&path) {
            Ok(stats) => {
                let (mut entries, unterminated) = match preloaded {
                    Some(loaded) => loaded,
                    None => read_file(&path)?,
                };
                if entries.is_empty() {
                    if stats.len() > 0 {
                        return Err(SessionError::InvalidFile {
                            app: self.environment.app_config().app_name().into(),
                            path,
                        });
                    }
                    entries.push(make_header(
                        &self.environment,
                        &self.cwd,
                        NewSessionOptions::default(),
                    )?);
                    if self.persist {
                        write_entries(&path, &entries, false)?;
                    }
                } else if migrate_session_entries_with(&mut entries, || {
                    self.environment.session_id(SessionIdKind::Entry)
                })? && self.persist
                {
                    write_entries(&path, &entries, false)?;
                } else if unterminated {
                    repair_missing_newline(&path)?;
                }
                self.state = SessionState::from_entries(entries, true);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.new_session(NewSessionOptions::default())?;
            }
            Err(error) => return Err(error.into()),
        }
        self.session_file = Some(path);
        Ok(())
    }

    fn persist_entry(&mut self, entry: &SessionEntry) -> SessionResult<()> {
        if !self.persist {
            return Ok(());
        }
        let Some(path) = &self.session_file else {
            return Ok(());
        };
        if self.state.flushed {
            append_to_file(path, entry)?;
        } else if self.state.has_conversation || is_conversation(entry) {
            self.state.entries.push(Arc::clone(entry));
            let result = write_entries(path, &self.state.entries, true);
            self.state.entries.pop();
            result?;
            self.state.flushed = true;
        }
        Ok(())
    }
}

impl SessionStorage for SessionManager {
    fn set_session_file(&mut self, path: &Path) -> SessionResult<()> {
        self.load_session_file(resolve_path(path, &self.environment)?, None)
    }

    fn new_session(&mut self, options: NewSessionOptions) -> SessionResult<Option<PathBuf>> {
        let header = make_header(&self.environment, &self.cwd, options)?;
        if self.persist {
            self.session_file = Some(self.session_dir.join(session_file_name(&header)));
        }
        self.state = SessionState::from_entries(vec![header], false);
        Ok(self.session_file.clone())
    }

    fn is_persisted(&self) -> bool {
        self.persist
    }

    fn get_cwd(&self) -> &Path {
        &self.cwd
    }

    fn get_session_dir(&self) -> &Path {
        &self.session_dir
    }

    fn get_custom_session_dir(&self) -> Option<&Path> {
        self.custom_dir.as_deref()
    }

    fn get_session_id(&self) -> &str {
        &self.state.id
    }

    fn session_time(&self) -> DateTime<Utc> {
        self.environment.session_time()
    }

    fn get_session_file(&self) -> Option<&Path> {
        self.session_file.as_deref()
    }

    fn get_leaf_id(&self) -> Option<&str> {
        self.state.leaf.as_deref()
    }

    fn get_entry(&self, id: &str) -> Option<&SessionEntry> {
        self.state
            .by_id
            .get(id)
            .map(|&index| &self.state.entries[index])
    }

    fn get_label(&self, id: &str) -> Option<&str> {
        self.state.labels.get(id).map(|(label, _)| label.as_str())
    }

    fn get_header(&self) -> Option<&SessionHeader> {
        self.state
            .entries
            .iter()
            .find(|entry| entry["type"] == "session")
    }

    fn get_entries(&self) -> Vec<SessionEntry> {
        self.state
            .entries
            .iter()
            .filter(|entry| entry["type"] != "session")
            .cloned()
            .collect()
    }

    fn get_entry_count(&self) -> usize {
        self.state.by_id.len()
    }

    fn get_children(&self, parent: &str) -> Vec<SessionEntry> {
        self.state
            .by_id
            .values()
            .map(|&index| &self.state.entries[index])
            .filter(|entry| entry["parentId"] == parent)
            .cloned()
            .collect()
    }

    fn get_session_name(&self) -> Option<String> {
        self.state
            .entries
            .iter()
            .rev()
            .find(|entry| entry["type"] == "session_info")
            .and_then(|entry| session_name(entry).map(str::to_owned))
    }

    fn get_tree(&self) -> Vec<SessionTreeNode> {
        let entries = self.get_entries();
        let by_id: HashMap<_, _> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| Some((entry["id"].as_str()?, index)))
            .collect();
        let mut children = vec![Vec::new(); entries.len()];
        let mut roots = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let parent = entry["parentId"]
                .as_str()
                .and_then(|id| by_id.get(id).copied());
            match parent.filter(|&parent| entries[parent]["id"] != entry["id"]) {
                Some(parent) => children[parent].push(index),
                None => roots.push(index),
            }
        }
        let times: Vec<_> = entries
            .iter()
            .map(|entry| entry["timestamp"].as_str().and_then(timestamp_ms))
            .collect();
        let mut nodes: Vec<_> = entries
            .into_iter()
            .map(|entry| {
                let label = entry["id"]
                    .as_str()
                    .and_then(|id| self.state.labels.get(id));
                Some(SessionTreeNode {
                    entry,
                    children: vec![],
                    label: label.map(|(label, _)| label.clone()),
                    label_timestamp: label.map(|(_, timestamp)| timestamp.clone()),
                })
            })
            .collect();
        let mut stack: Vec<_> = roots.iter().rev().map(|&index| (index, false)).collect();
        let mut tree = Vec::with_capacity(roots.len());
        while let Some((index, ready)) = stack.pop() {
            if ready {
                let branch: Vec<_> = children[index]
                    .iter()
                    .filter_map(|&child| nodes[child].take())
                    .collect();
                if let Some(node) = &mut nodes[index] {
                    node.children = branch;
                }
                continue;
            }
            for siblings in children[index].split_mut(|&child| times[child].is_none()) {
                siblings.sort_by_key(|&child| times[child]);
            }
            stack.push((index, true));
            stack.extend(children[index].iter().rev().map(|&child| (child, false)));
        }
        tree.extend(roots.into_iter().filter_map(|index| nodes[index].take()));
        tree
    }

    fn branch(&mut self, from_id: &str) -> SessionResult<()> {
        if self.get_entry(from_id).is_none() {
            return Err(SessionError::EntryNotFound(from_id.into()));
        }
        self.state.leaf = Some(from_id.into());
        Ok(())
    }

    fn reset_leaf(&mut self) {
        self.state.leaf = None;
    }

    fn create_branched_session(&mut self, leaf_id: &str) -> SessionResult<Option<PathBuf>> {
        let path = self.get_branch(Some(leaf_id));
        if path.is_empty() {
            return Err(SessionError::EntryNotFound(leaf_id.into()));
        }
        let header = make_header(
            &self.environment,
            &self.cwd,
            NewSessionOptions {
                id: None,
                parent_session: self.session_file.clone().filter(|_| self.persist),
            },
        )?;
        let mut entries = vec![Arc::clone(&header)];
        let mut replacements = HashMap::new();
        let mut pending_label_ids = Vec::new();
        let mut parent_id = Value::Null;
        let mut ids = IndexMap::new();
        for original in &path {
            if original["type"] == "label" {
                if let Some(id) = original["id"].as_str() {
                    pending_label_ids.push(id);
                }
                continue;
            }
            let mut entry = Arc::clone(original);
            if let Some(id) = original["id"].as_str() {
                for label_id in pending_label_ids.drain(..) {
                    replacements.insert(label_id, id);
                }
                ids.insert(id.to_owned(), ());
            }
            let kept = if entry["type"] == "compaction" && entry["firstKeptEntryId"] != entry["id"]
            {
                entry["firstKeptEntryId"]
                    .as_str()
                    .and_then(|id| replacements.get(id).copied())
            } else {
                None
            };
            if entry["parentId"] != parent_id || kept.is_some() {
                let edited = Arc::make_mut(&mut entry);
                edited["parentId"] = parent_id;
                if let Some(kept) = kept {
                    edited["firstKeptEntryId"] = json!(kept);
                }
            }
            parent_id = entry["id"].clone();
            entries.push(entry);
        }

        for (target, (label, timestamp)) in &self.state.labels {
            if !ids.contains_key(target) {
                continue;
            }
            let id = generate_id(
                || self.environment.session_id(SessionIdKind::Entry),
                |id| ids.contains_key(id),
            )?;
            let entry = json!({
                "type": "label", "id": id, "parentId": parent_id, "timestamp": timestamp,
                "targetId": target, "label": label,
            });
            parent_id = json!(id);
            ids.insert(id, ());
            entries.push(Arc::new(entry));
        }

        let new_file = self
            .persist
            .then(|| self.session_dir.join(session_file_name(&header)));
        let mut state = SessionState::from_entries(entries, false);
        if let Some(file) = &new_file {
            if state.has_conversation {
                write_entries(file, &state.entries, false)?;
                state.flushed = true;
            }
            self.session_file = new_file.clone();
        }
        self.state = state;
        Ok(new_file)
    }

    fn append_record(
        &mut self,
        kind: &str,
        mut data: Map<String, Value>,
        parent: AppendParent<'_>,
    ) -> SessionResult<SessionEntry> {
        let parent = match parent {
            AppendParent::Current => self.get_leaf_id(),
            AppendParent::Root => None,
            AppendParent::Entry(id) if self.get_entry(id).is_some() => Some(id),
            AppendParent::Entry(id) => return Err(SessionError::EntryNotFound(id.into())),
        };
        let id = generate_id(
            || self.environment.session_id(SessionIdKind::Entry),
            |id| self.state.by_id.contains_key(id),
        )?;
        let timestamp = format_session_time(self.session_time());
        let mut record = fields([("type", json!(kind))]);
        let base = fields([
            ("id", json!(id)),
            ("parentId", json!(parent)),
            ("timestamp", json!(timestamp)),
        ]);
        if kind == "compaction" {
            if data.get("firstKeptEntryId").is_none_or(Value::is_null) {
                data.insert("firstKeptEntryId".into(), json!(id));
            }
            if let Some(system) = data.get_mut("systemMessage") {
                system["timestamp"] = json!(timestamp_ms(&timestamp));
            }
        }
        if matches!(kind, "custom" | "custom_message") {
            record.extend(data);
            record.extend(base);
        } else {
            record.extend(base);
            record.extend(data);
        }
        let entry = Arc::new(Value::Object(record));
        self.persist_entry(&entry)?;
        let index = self.state.entries.len();
        self.state.entries.push(Arc::clone(&entry));
        self.state.index_entry(index);
        Ok(entry)
    }
}

fn fields<const N: usize>(values: [(&str, Value); N]) -> Map<String, Value> {
    values
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn insert_option(data: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        data.insert(key.into(), value);
    }
}

fn insert_summary(
    data: &mut Map<String, Value>,
    metadata: SummaryMetadata,
) -> serde_json::Result<()> {
    insert_option(data, "details", metadata.details);
    insert_option(
        data,
        "usage",
        metadata.usage.map(serde_json::to_value).transpose()?,
    );
    insert_option(
        data,
        "fromHook",
        metadata.from_hook.map(|value| json!(value)),
    );
    Ok(())
}

fn entry_id(entry: SessionEntry) -> String {
    entry["id"].as_str().unwrap_or_default().to_owned()
}

fn is_conversation(entry: &Value) -> bool {
    entry["type"] == "message"
        && matches!(
            entry["message"]["role"].as_str(),
            Some("user" | "assistant")
        )
}

fn session_name(entry: &Value) -> Option<&str> {
    entry["name"]
        .as_str()
        .map(trim_js)
        .filter(|name| !name.is_empty())
}

pub(super) fn format_session_time(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn make_header(
    environment: &SessionEnvironment,
    cwd: &Path,
    options: NewSessionOptions,
) -> SessionResult<SessionHeader> {
    let id = match options.id {
        Some(id) => {
            assert_valid_session_id(&id)?;
            id
        }
        None => environment.session_id(SessionIdKind::Header).to_string(),
    };
    let mut header = fields([
        ("type", json!("session")),
        ("version", json!(CURRENT_SESSION_VERSION)),
        ("id", json!(id)),
        (
            "timestamp",
            json!(format_session_time(environment.session_time())),
        ),
        ("cwd", json!(cwd.to_string_lossy())),
    ]);
    insert_option(
        &mut header,
        "parentSession",
        options
            .parent_session
            .map(|path| json!(path.to_string_lossy())),
    );
    Ok(Arc::new(Value::Object(header)))
}

fn session_file_name(header: &SessionHeader) -> String {
    let timestamp = header["timestamp"]
        .as_str()
        .unwrap_or_default()
        .replace([':', '.'], "-");
    let id = header["id"].as_str().unwrap_or_default();
    format!("{timestamp}_{id}.jsonl")
}

fn generate_id(
    next_id: impl Fn() -> Uuid,
    contains: impl Fn(&str) -> bool,
) -> SessionResult<String> {
    const ATTEMPTS_PER_FORMAT: usize = 100;
    for _ in 0..ATTEMPTS_PER_FORMAT {
        let id = next_id().simple().to_string();
        let short = &id[..8];
        if !contains(short) {
            return Ok(short.to_owned());
        }
    }
    for _ in 0..ATTEMPTS_PER_FORMAT {
        let id = next_id().to_string();
        if !contains(&id) {
            return Ok(id);
        }
    }
    Err(SessionError::EntryIdExhausted)
}
