use std::sync::Arc;

use indexmap::IndexMap;
use pixy_ai::types::{AssistantMessage, InputModality, Model, ModelCost, ThinkingLevel};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    extensions::VirtualModelDefinition, messages::AgentMessage, session_manager::SessionEntry,
};

pub use pixy_identity::{
    EXTENSION_VIRTUAL_MODEL_API as VIRTUAL_MODEL_API,
    SESSION_VIRTUAL_MODEL_STATE as VIRTUAL_MODEL_STATE_ENTRY,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualModelStateData {
    pub provider: String,
    pub model_id: String,
    pub state: Value,
}

const THINKING_LEVELS: [ThinkingLevel; 7] = [
    ThinkingLevel::Off,
    ThinkingLevel::Minimal,
    ThinkingLevel::Low,
    ThinkingLevel::Medium,
    ThinkingLevel::High,
    ThinkingLevel::Xhigh,
    ThinkingLevel::Max,
];

pub fn is_virtual_model(api: &str) -> bool {
    api == VIRTUAL_MODEL_API
}

pub fn find_latest_response(messages: &[AgentMessage]) -> Option<AssistantMessage> {
    messages.iter().rev().find_map(|message| {
        if message["role"] != "assistant"
            || message["stopReason"] == "error"
            || message["stopReason"] == "aborted"
        {
            return None;
        }
        serde_json::from_value((**message).clone()).ok()
    })
}

pub fn message_thinking_level(message: &AssistantMessage) -> Option<ThinkingLevel> {
    serde_json::from_value(message.metadata.get("thinkingLevel")?.clone()).ok()
}

pub fn get_branch_selection(
    branch: &[SessionEntry],
    get_model: &dyn Fn(&str, &str) -> Option<Arc<Model>>,
) -> Option<(String, String)> {
    for (index, entry) in branch.iter().enumerate().rev() {
        if entry["type"] == "model_change" {
            return Some((
                entry["provider"].as_str().unwrap_or_default().to_owned(),
                entry["modelId"].as_str().unwrap_or_default().to_owned(),
            ));
        }
        let message = &entry["message"];
        if entry["type"] == "message"
            && message["role"] == "assistant"
            && !message["api"].as_str().is_some_and(is_virtual_model)
        {
            let response = (
                message["provider"].as_str().unwrap_or_default().to_owned(),
                message["model"].as_str().unwrap_or_default().to_owned(),
            );
            let change = find_last_model_change(branch, index);
            let model = change
                .as_ref()
                .and_then(|(provider, model_id)| get_model(provider, model_id));
            return Some(match (change, model) {
                (Some(change), Some(model)) if is_virtual_model(&model.api) => change,
                _ => response,
            });
        }
    }
    None
}

fn find_last_model_change(branch: &[SessionEntry], before: usize) -> Option<(String, String)> {
    branch[..before]
        .iter()
        .rev()
        .find(|entry| entry["type"] == "model_change")
        .map(|entry| {
            (
                entry["provider"].as_str().unwrap_or_default().to_owned(),
                entry["modelId"].as_str().unwrap_or_default().to_owned(),
            )
        })
}

pub fn get_virtual_model_state(
    branch: &[SessionEntry],
    provider: &str,
    model_id: &str,
) -> Option<Value> {
    branch.iter().rev().find_map(|entry| {
        if entry["type"] != "custom" || entry["customType"] != VIRTUAL_MODEL_STATE_ENTRY {
            return None;
        }
        let data = &entry["data"];
        (data["provider"] == provider && data["modelId"] == model_id)
            .then(|| data.get("state").cloned())
            .flatten()
    })
}

pub fn create_virtual_model(definition: &VirtualModelDefinition) -> Model {
    let levels = definition
        .thinking_levels
        .clone()
        .unwrap_or_else(|| vec![ThinkingLevel::Off]);
    let mut thinking_level_map = IndexMap::new();
    for level in THINKING_LEVELS {
        let value = levels
            .contains(&level)
            .then(|| thinking_level_name(level).to_owned());
        thinking_level_map.insert(level, value);
    }
    Model {
        id: definition.id.clone(),
        name: definition.name.clone(),
        api: VIRTUAL_MODEL_API.to_owned(),
        provider: definition.provider.clone(),
        base_url: String::new(),
        input: definition
            .input
            .clone()
            .unwrap_or_else(|| vec![InputModality::Text, InputModality::Image]),
        reasoning: levels.iter().any(|level| *level != ThinkingLevel::Off),
        cost: ModelCost::default(),
        context_window: definition.context_window.unwrap_or(0),
        max_tokens: definition.max_tokens.unwrap_or(0),
        headers: IndexMap::new(),
        compat: None,
        thinking_level_map,
        sampling_params: Default::default(),
        sampling_params_by_thinking_level: IndexMap::new(),
        model_type: None,
        input_limits: None,
        prompt_cache: None,
    }
}

pub fn thinking_level_name(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "off",
        ThinkingLevel::Minimal => "minimal",
        ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High => "high",
        ThinkingLevel::Xhigh => "xhigh",
        ThinkingLevel::Max => "max",
    }
}
