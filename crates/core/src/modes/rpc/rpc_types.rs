//! RPC protocol types for headless operation.
//!
//! Commands are sent as JSON lines on stdin. Responses and events are emitted as JSON lines on
//! stdout.

use std::path::PathBuf;

use pixy_ai::types::{Model, ThinkingLevel};
use serde_json::{Map, Value, json};

use crate::core::{
    agent_session::{PromptDisposition, QueuedInputDisposition, thinking_level_name},
    model_config::ConfiguredModel,
    source_info::{SourceInfo, SourceOrigin},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RpcSlashCommandSource {
    Extension,
    Prompt,
    Skill,
}

impl RpcSlashCommandSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extension => "extension",
            Self::Prompt => "prompt",
            Self::Skill => "skill",
        }
    }
}

/// A command available for invocation via prompt.
#[derive(Clone, Debug)]
pub struct RpcSlashCommand {
    pub name: String,
    pub description: Option<String>,
    pub source: RpcSlashCommandSource,
    pub source_info: SourceInfo,
}

fn path_text(path: &std::path::Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

pub fn source_info_to_value(info: &SourceInfo) -> Value {
    let mut wire = Map::new();
    wire.insert("path".into(), path_text(&info.path));
    wire.insert("source".into(), json!(info.source));
    wire.insert("scope".into(), json!(info.scope.as_str()));
    wire.insert(
        "origin".into(),
        json!(match info.origin {
            SourceOrigin::Package => "package",
            SourceOrigin::TopLevel => "top-level",
        }),
    );
    if let Some(base_dir) = &info.base_dir {
        wire.insert("baseDir".into(), path_text(base_dir));
    }
    if let Some(changelog_path) = &info.changelog_path {
        wire.insert("changelogPath".into(), path_text(changelog_path));
    }
    Value::Object(wire)
}

impl RpcSlashCommand {
    pub fn to_value(&self) -> Value {
        let mut wire = Map::new();
        wire.insert("name".into(), json!(self.name));
        if let Some(description) = &self.description {
            wire.insert("description".into(), json!(description));
        }
        wire.insert("source".into(), json!(self.source.as_str()));
        wire.insert("sourceInfo".into(), source_info_to_value(&self.source_info));
        Value::Object(wire)
    }
}

pub fn queue_mode_name(mode: pixy_agent::types::QueueMode) -> &'static str {
    match mode {
        pixy_agent::types::QueueMode::All => "all",
        pixy_agent::types::QueueMode::OneAtATime => "one-at-a-time",
    }
}

pub fn parse_queue_mode(name: &str) -> Option<pixy_agent::types::QueueMode> {
    match name {
        "all" => Some(pixy_agent::types::QueueMode::All),
        "one-at-a-time" => Some(pixy_agent::types::QueueMode::OneAtATime),
        _ => None,
    }
}

pub fn prompt_disposition_name(disposition: PromptDisposition) -> &'static str {
    match disposition {
        PromptDisposition::Handled => "handled",
        PromptDisposition::Queued => "queued",
        PromptDisposition::Started => "started",
    }
}

pub fn queued_disposition_name(disposition: QueuedInputDisposition) -> &'static str {
    match disposition {
        QueuedInputDisposition::Handled => "handled",
        QueuedInputDisposition::Queued => "queued",
    }
}

#[derive(Clone, Debug)]
pub struct RpcSessionState {
    pub model: Option<Value>,
    pub thinking_level: ThinkingLevel,
    pub is_streaming: bool,
    pub is_compacting: bool,
    pub steering_mode: pixy_agent::types::QueueMode,
    pub follow_up_mode: pixy_agent::types::QueueMode,
    pub session_file: Option<PathBuf>,
    pub session_id: String,
    pub session_name: Option<String>,
    pub auto_compaction_enabled: bool,
    pub message_count: usize,
    pub pending_message_count: usize,
}

const MODEL_KEY_ORDER: [&str; 10] = [
    "id",
    "name",
    "api",
    "provider",
    "baseUrl",
    "reasoning",
    "input",
    "cost",
    "contextWindow",
    "maxTokens",
];

/// A model as the original lists it: the catalog keys come first in the original's order, then
/// any optional keys in the order the model type serializes them.
pub fn model_value(model: &impl serde::Serialize) -> serde_json::Result<Value> {
    let Value::Object(mut wire) = serde_json::to_value(model)? else {
        return serde_json::to_value(model);
    };
    let mut ordered = Map::new();
    for key in MODEL_KEY_ORDER {
        if let Some(value) = wire.shift_remove(key) {
            ordered.insert(key.to_owned(), value);
        }
    }
    ordered.extend(wire);
    Ok(Value::Object(ordered))
}

pub fn configured_model_value(model: &ConfiguredModel) -> serde_json::Result<Value> {
    if model.wire_order.is_some() {
        serde_json::to_value(model)
    } else {
        model_value(model)
    }
}

impl RpcSessionState {
    pub fn model_value(model: Option<&Model>) -> serde_json::Result<Option<Value>> {
        model.map(model_value).transpose()
    }

    pub fn to_value(&self) -> Value {
        let mut wire = Map::new();
        if let Some(model) = &self.model {
            wire.insert("model".into(), model.clone());
        }
        wire.insert(
            "thinkingLevel".into(),
            json!(thinking_level_name(self.thinking_level)),
        );
        wire.insert("isStreaming".into(), json!(self.is_streaming));
        wire.insert("isCompacting".into(), json!(self.is_compacting));
        wire.insert(
            "steeringMode".into(),
            json!(queue_mode_name(self.steering_mode)),
        );
        wire.insert(
            "followUpMode".into(),
            json!(queue_mode_name(self.follow_up_mode)),
        );
        if let Some(file) = &self.session_file {
            wire.insert("sessionFile".into(), path_text(file));
        }
        wire.insert("sessionId".into(), json!(self.session_id));
        if let Some(name) = &self.session_name {
            wire.insert("sessionName".into(), json!(name));
        }
        wire.insert(
            "autoCompactionEnabled".into(),
            json!(self.auto_compaction_enabled),
        );
        wire.insert("messageCount".into(), json!(self.message_count));
        wire.insert(
            "pendingMessageCount".into(),
            json!(self.pending_message_count),
        );
        Value::Object(wire)
    }
}
