//! RPC protocol types for headless operation.
//!
//! Commands are sent as JSON lines on stdin. Responses and events are emitted as JSON lines on
//! stdout.

use std::{path::PathBuf, time::SystemTime};

use futures::future::BoxFuture;
pub use pixy_agent::AgentMessage;
use pixy_agent::types::QueueMode;
use pixy_ai::types::{Model, ThinkingLevel};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use uuid::Uuid;

use crate::core::{
    agent_session::{PromptDisposition, QueuedInputDisposition, thinking_level_name},
    agent_session_runtime::ConversationKey,
    extensions::{AskAnswer, AskQuestion},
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

#[derive(Clone, PartialEq)]
pub enum RpcStatePatch {
    Model {
        model: Option<Value>,
        thinking_level: ThinkingLevel,
    },
    SteeringMode(QueueMode),
    FollowUpMode(QueueMode),
    AutoCompaction(bool),
}

impl RpcStatePatch {
    pub fn into_wire_fields(self) -> Map<String, Value> {
        match self {
            Self::Model {
                model,
                thinking_level,
            } => Map::from_iter([
                ("model".into(), model.unwrap_or(Value::Null)),
                (
                    "thinkingLevel".into(),
                    json!(thinking_level_name(thinking_level)),
                ),
            ]),
            Self::SteeringMode(mode) => {
                Map::from_iter([("steeringMode".into(), json!(queue_mode_name(mode)))])
            }
            Self::FollowUpMode(mode) => {
                Map::from_iter([("followUpMode".into(), json!(queue_mode_name(mode)))])
            }
            Self::AutoCompaction(enabled) => {
                Map::from_iter([("autoCompactionEnabled".into(), json!(enabled))])
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostedQueue {
    pub steering: Vec<String>,
    pub follow_up: Vec<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcUiQuestionKind {
    Select,
    Confirm,
    Input,
    Editor,
    Ask,
}

impl RpcUiQuestionKind {
    pub fn accepts(self, answer: &Value) -> bool {
        match self {
            Self::Confirm => answer["confirmed"].is_boolean(),
            Self::Select | Self::Input | Self::Editor => answer["value"].is_string(),
            Self::Ask => RpcAskResponse::parse(answer).is_some(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RpcAskResponse {
    pub answers: Vec<AskAnswer>,
}

impl RpcAskResponse {
    fn parse(answer: &Value) -> Option<Self> {
        let answers = answer.get("answers")?.as_array()?;
        if !answers.iter().all(Value::is_object) {
            return None;
        }
        Self::deserialize(answer).ok()
    }
}

pub struct RpcQuestionSources {
    pub(super) id: Box<dyn Fn() -> Uuid + Send + Sync>,
    pub(super) tokio_now: Box<dyn Fn() -> Instant + Send + Sync>,
    pub(super) sleep_until: Box<dyn Fn(Instant) -> BoxFuture<'static, ()> + Send + Sync>,
    pub(super) wall_now: Box<dyn Fn() -> SystemTime + Send + Sync>,
}

impl RpcQuestionSources {
    pub fn new(
        id: impl Fn() -> Uuid + Send + Sync + 'static,
        tokio_now: impl Fn() -> Instant + Send + Sync + 'static,
        sleep_until: impl Fn(Instant) -> BoxFuture<'static, ()> + Send + Sync + 'static,
        wall_now: impl Fn() -> SystemTime + Send + Sync + 'static,
    ) -> Self {
        Self {
            id: Box::new(id),
            tokio_now: Box::new(tokio_now),
            sleep_until: Box::new(sleep_until),
            wall_now: Box::new(wall_now),
        }
    }
}

impl Default for RpcQuestionSources {
    fn default() -> Self {
        Self::new(
            system_question_id,
            system_question_tokio_time,
            |deadline| Box::pin(tokio::time::sleep_until(deadline)),
            system_question_wall_time,
        )
    }
}

fn system_question_id() -> Uuid {
    Uuid::new_v4()
}

fn system_question_tokio_time() -> Instant {
    Instant::now()
}

fn system_question_wall_time() -> SystemTime {
    SystemTime::now()
}

pub struct RpcUiQuestion {
    pub key: ConversationKey,
    pub request_id: String,
    pub kind: RpcUiQuestionKind,
    pub payload: Map<String, Value>,
    pub requested_at: Option<u64>,
    pub expires_at: Option<u64>,
}

impl RpcUiQuestion {
    pub(super) fn answer_resolution(&self, answer: &Value) -> Option<RpcUiResolution> {
        if answer["cancelled"] == true {
            return (!matches!(self.kind, RpcUiQuestionKind::Ask)
                || answer.as_object()?.len() == 1)
                .then_some(RpcUiResolution::Cancelled);
        }
        let accepted = match self.kind {
            RpcUiQuestionKind::Ask => {
                let response = RpcAskResponse::parse(answer)?;
                let questions =
                    Vec::<AskQuestion>::deserialize(self.payload.get("questions")?).ok()?;
                response.answers.len() == questions.len()
                    && response
                        .answers
                        .iter()
                        .zip(&questions)
                        .all(|(answer, question)| answer.fits(question))
            }
            kind => kind.accepts(answer),
        };
        accepted.then_some(RpcUiResolution::Answered)
    }

    pub fn request_wire(&self) -> Map<String, Value> {
        let mut wire = Map::from_iter([
            ("type".into(), json!("extension_ui_request")),
            ("id".into(), json!(self.request_id)),
            ("method".into(), json!(self.kind)),
        ]);
        wire.extend(self.payload.clone());
        wire
    }

    pub fn snapshot_wire(&self) -> Value {
        let mut payload = self.request_wire();
        payload.swap_remove("method");
        payload.swap_remove("type");
        payload.swap_remove("id");
        let mut snapshot = json!({
            "key": self.key, "requestId": self.request_id, "method": self.kind, "payload": payload,
        });
        if let Some(requested_at) = self.requested_at {
            snapshot["requestedAt"] = json!(requested_at);
        }
        if let Some(expires_at) = self.expires_at {
            snapshot["expiresAt"] = json!(expires_at);
        }
        snapshot
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcUiResolution {
    Answered,
    Expired,
    Cancelled,
    Superseded,
    Closed,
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

    pub fn into_wire_fields(self) -> Map<String, Value> {
        let mut wire = Map::new();
        if let Some(model) = self.model {
            wire.insert("model".into(), model);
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
        wire
    }
}
