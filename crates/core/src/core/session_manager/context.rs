use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use serde_json::{Value, json};

use crate::core::{
    host_context::HOST_CONTEXT_ROLE,
    messages::{
        AgentMessage, create_branch_summary_message, create_compaction_summary_message,
        create_custom_message, nonempty, text_block,
    },
};

use super::{SessionEntry, SessionError, SessionResult};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModel {
    pub provider: String,
    pub model_id: String,
}

impl SessionModel {
    fn from_values(provider: &Value, model_id: &Value) -> Self {
        Self {
            provider: provider.as_str().unwrap_or_default().into(),
            model_id: model_id.as_str().unwrap_or_default().into(),
        }
    }

    pub(crate) fn from_assistant_message(message: &Value) -> Self {
        Self::from_values(&message["provider"], &message["model"])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionContext {
    pub messages: Vec<AgentMessage>,
    pub thinking_level: String,
    pub model: Option<SessionModel>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectedSessionEntry {
    pub source_entry: SessionEntry,
    pub messages: Vec<AgentMessage>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionProjection {
    pub entries: Vec<ProjectedSessionEntry>,
    pub messages: Vec<AgentMessage>,
    pub thinking_level: String,
    pub model: Option<SessionModel>,
}

impl From<SessionProjection> for SessionContext {
    fn from(projection: SessionProjection) -> Self {
        Self {
            messages: projection.messages,
            thinking_level: projection.thinking_level,
            model: projection.model,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ContextLeaf<'a> {
    #[default]
    Latest,
    Root,
    Entry(&'a str),
}

pub fn get_latest_compaction_entry(entries: &[SessionEntry]) -> Option<&SessionEntry> {
    entries
        .iter()
        .rev()
        .find(|entry| entry["type"] == "compaction")
}

fn indexed_path(entries: &[SessionEntry], leaf: ContextLeaf<'_>) -> Vec<SessionEntry> {
    if leaf == ContextLeaf::Root {
        return Vec::new();
    }
    let by_id: HashMap<_, _> = entries
        .iter()
        .filter_map(|entry| Some((entry["id"].as_str()?, entry)))
        .collect();
    let selected = match leaf {
        ContextLeaf::Entry(id) => by_id.get(id).copied(),
        _ => None,
    };
    follow_path(selected.or_else(|| entries.last()), |id| {
        by_id.get(id).copied()
    })
}

pub(super) fn follow_path<'a>(
    mut entry: Option<&'a SessionEntry>,
    find: impl Fn(&str) -> Option<&'a SessionEntry>,
) -> Vec<SessionEntry> {
    let mut path = Vec::new();
    let mut visited = HashSet::new();
    while let Some(current) = entry {
        if !visited.insert(Arc::as_ptr(current)) {
            break;
        }
        path.push(Arc::clone(current));
        entry = nonempty(&current["parentId"]).and_then(&find);
    }
    path.reverse();
    path
}

pub fn session_entry_to_context_messages(entry: &SessionEntry) -> Vec<AgentMessage> {
    let timestamp = entry["timestamp"].as_str().unwrap_or_default();
    match entry["type"].as_str() {
        Some("message") => {
            let message = &entry["message"];
            let default = match message["role"].as_str() {
                Some("system") => json!(""),
                Some("user" | "assistant" | "toolResult") => json!([]),
                _ => Value::Null,
            };
            if !default.is_null() && message["content"].is_null() {
                let mut message = message.clone();
                message["content"] = default;
                return vec![AgentMessage::new(message)];
            }
            vec![AgentMessage::from_entry(entry, "message")]
        }
        Some("custom_message") => {
            let empty = json!([]);
            let content = &entry["content"];
            vec![create_custom_message(
                &entry["customType"],
                if content.is_null() { &empty } else { content },
                &entry["display"],
                entry.get("details"),
                timestamp,
            )]
        }
        Some("branch_summary") if nonempty(&entry["summary"]).is_some() => {
            vec![create_branch_summary_message(
                &entry["summary"],
                &entry["fromId"],
                timestamp,
            )]
        }
        Some("compaction") => {
            let summary = create_compaction_summary_message(
                &entry["summary"],
                &entry["tokensBefore"],
                timestamp,
            );
            let system = (!entry["systemMessage"].is_null())
                .then(|| AgentMessage::from_entry(entry, "systemMessage"));
            system
                .into_iter()
                .chain(
                    entry["hostContext"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .cloned()
                        .map(AgentMessage::new),
                )
                .chain(std::iter::once(summary))
                .collect()
        }
        _ => vec![],
    }
}

pub fn build_context_entries(entries: &[SessionEntry], leaf: ContextLeaf<'_>) -> Vec<SessionEntry> {
    compact_path(indexed_path(entries, leaf))
}

pub(super) fn compact_path(mut path: Vec<SessionEntry>) -> Vec<SessionEntry> {
    let Some(compaction) = get_latest_compaction_entry(&path) else {
        return path;
    };
    let compaction_id = &compaction["id"];
    let Some(compaction_index) = path.iter().position(|entry| entry["id"] == *compaction_id) else {
        return path;
    };
    let first_kept = path[..compaction_index]
        .iter()
        .position(|entry| entry["id"] == compaction["firstKeptEntryId"])
        .unwrap_or(compaction_index);
    let mut context = Vec::with_capacity(path.len() - first_kept);
    context.push(Arc::clone(compaction));
    context.extend(path.drain(first_kept..compaction_index).filter(|entry| {
        !(entry["type"] == "message"
            && matches!(
                entry["message"]["role"].as_str(),
                Some("system" | HOST_CONTEXT_ROLE)
            ))
    }));
    context.extend(path.drain(first_kept + 1..));
    context
}

pub(super) fn editable_role(message: &Value) -> Option<&str> {
    message["role"]
        .as_str()
        .filter(|role| matches!(*role, "user" | "assistant" | "toolResult" | "custom"))
}

pub(super) fn normalize_replacement(replacement: Value, role: &str) -> Value {
    if matches!(role, "assistant" | "toolResult")
        && let Some(text) = replacement["content"].as_str()
    {
        return json!({"content": text_block(text)});
    }
    replacement
}

pub(super) fn validate_context_edit(
    target_id: &str,
    replacement: Value,
    find: Option<&SessionEntry>,
    branch: &[SessionEntry],
) -> SessionResult<Value> {
    if !replacement.is_null()
        && !replacement["content"].is_string()
        && !replacement["content"].is_array()
    {
        return Err(SessionError::InvalidReplacement);
    }
    let target = find.ok_or_else(|| SessionError::EntryNotFound(target_id.into()))?;
    if !branch.iter().any(|entry| entry["id"] == target_id) {
        return Err(SessionError::EntryNotOnBranch(target_id.into()));
    }
    let role = if target["type"] == "custom_message" {
        Some("custom")
    } else if target["type"] == "message" {
        editable_role(&target["message"]).filter(|role| *role != "custom")
    } else {
        None
    }
    .ok_or_else(|| SessionError::EntryNotEditable(target_id.into()))?;
    Ok(normalize_replacement(replacement, role))
}

pub fn project_context_entry(
    entry: &SessionEntry,
    edit: Option<&SessionEntry>,
) -> Vec<AgentMessage> {
    let messages = session_entry_to_context_messages(entry);
    let Some(edit) = edit else {
        return messages;
    };
    let replacement = &edit["replacement"];
    if replacement.is_null() {
        return vec![];
    }
    messages
        .into_iter()
        .map(|message| {
            let Some(role) = editable_role(&message) else {
                return message;
            };
            let replacement = normalize_replacement(replacement.clone(), role);
            let mut message = message.into_value();
            message["content"] = replacement["content"].clone();
            AgentMessage::new(message)
        })
        .collect()
}

pub fn build_session_projection(
    entries: &[SessionEntry],
    leaf: ContextLeaf<'_>,
) -> SessionProjection {
    project_path(indexed_path(entries, leaf))
}

pub(super) fn project_path(path: Vec<SessionEntry>) -> SessionProjection {
    let mut thinking_level = "off".to_owned();
    let mut model = None;
    for entry in &path {
        match entry["type"].as_str() {
            Some("thinking_level_change") => {
                thinking_level = entry["thinkingLevel"].as_str().unwrap_or_default().into();
            }
            Some("model_change") => {
                model = Some(SessionModel::from_values(
                    &entry["provider"],
                    &entry["modelId"],
                ));
            }
            Some("message") if entry["message"]["role"] == "assistant" => {
                model = Some(SessionModel::from_assistant_message(&entry["message"]));
            }
            _ => {}
        }
    }
    let path = compact_path(path);
    let edits: HashMap<_, _> = path
        .iter()
        .filter(|entry| entry["type"] == "context_edit")
        .filter_map(|entry| Some((entry["targetId"].as_str()?, entry)))
        .collect();
    let entries: Vec<_> = path
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let messages = if index > 0 && entry["type"] == "compaction" {
                vec![]
            } else {
                let edit = entry["id"].as_str().and_then(|id| edits.get(id).copied());
                project_context_entry(entry, edit)
            };
            ProjectedSessionEntry {
                source_entry: Arc::clone(entry),
                messages,
            }
        })
        .collect();
    let messages = entries
        .iter()
        .flat_map(|entry| entry.messages.iter().cloned())
        .collect();
    SessionProjection {
        entries,
        messages,
        thinking_level,
        model,
    }
}

pub fn build_session_context(entries: &[SessionEntry], leaf: ContextLeaf<'_>) -> SessionContext {
    build_session_projection(entries, leaf).into()
}
