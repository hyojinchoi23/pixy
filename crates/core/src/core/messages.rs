use std::{ops::Deref, sync::Arc};

use indexmap::IndexMap;
use pixy_ai::types::Message;
use serde_json::{Map, Value, json};

use super::host_context::HOST_CONTEXT_ROLE;

pub const COMPACTION_SUMMARY_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
pub const COMPACTION_SUMMARY_SUFFIX: &str = "\n</summary>";
pub const BRANCH_SUMMARY_PREFIX: &str =
    "The following is a summary of a branch that this conversation came back from:\n\n<summary>\n";
pub const BRANCH_SUMMARY_SUFFIX: &str = "</summary>";

#[derive(Clone, Debug)]
pub struct AgentMessage {
    record: Arc<Value>,
    field: Option<&'static str>,
}

impl AgentMessage {
    pub fn new(message: Value) -> Self {
        Self::from(Arc::new(message))
    }

    pub fn from_ai(message: &Message) -> serde_json::Result<Self> {
        serde_json::to_value(message).map(Self::new)
    }

    pub fn to_ai(&self) -> serde_json::Result<Message> {
        serde_json::from_value((**self).clone())
    }

    pub fn into_value(self) -> Value {
        match self.field {
            Some(field) => self.record[field].clone(),
            None => Arc::unwrap_or_clone(self.record),
        }
    }

    pub(crate) fn from_entry(record: &Arc<Value>, field: &'static str) -> Self {
        Self {
            record: Arc::clone(record),
            field: Some(field),
        }
    }
}

impl From<Arc<Value>> for AgentMessage {
    fn from(record: Arc<Value>) -> Self {
        Self {
            record,
            field: None,
        }
    }
}

impl Deref for AgentMessage {
    type Target = Value;

    fn deref(&self) -> &Value {
        match self.field {
            Some(field) => &self.record[field],
            None => &self.record,
        }
    }
}

impl PartialEq for AgentMessage {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

pub fn create_branch_summary_message(
    summary: &Value,
    from_id: &Value,
    timestamp: &str,
) -> AgentMessage {
    AgentMessage::new(json!({
        "role": "branchSummary", "summary": summary, "fromId": from_id,
        "timestamp": timestamp_ms(timestamp),
    }))
}

pub fn create_compaction_summary_message(
    summary: &Value,
    tokens_before: &Value,
    timestamp: &str,
) -> AgentMessage {
    AgentMessage::new(json!({
        "role": "compactionSummary", "summary": summary, "tokensBefore": tokens_before,
        "timestamp": timestamp_ms(timestamp),
    }))
}

pub fn create_custom_message(
    custom_type: &Value,
    content: &Value,
    display: &Value,
    details: Option<&Value>,
    timestamp: &str,
) -> AgentMessage {
    let mut message = Map::from_iter([
        ("role".into(), json!("custom")),
        ("customType".into(), custom_type.clone()),
        ("content".into(), content.clone()),
        ("display".into(), display.clone()),
    ]);
    if let Some(details) = details {
        message.insert("details".into(), details.clone());
    }
    message.insert("timestamp".into(), json!(timestamp_ms(timestamp)));
    AgentMessage::new(Value::Object(message))
}

pub fn bash_truncation_note(message: &Value) -> String {
    if let Some(path) = nonempty(&message["fullOutputPath"]) {
        format!("Output truncated. Full output: {path}")
    } else if let Some(error) = nonempty(&message["fullOutputError"]) {
        format!("Output truncated. Could not save the full output: {error}")
    } else {
        "Output truncated".into()
    }
}

pub fn bash_execution_to_text(message: &Value) -> String {
    let command = message["command"].as_str().unwrap_or_default();
    let mut text = format!("Ran `{command}`\n");
    if let Some(output) = nonempty(&message["output"]) {
        text.push_str(&format!("```\n{output}\n```"));
    } else {
        text.push_str("(no output)");
    }
    if message["cancelled"] == true {
        text.push_str("\n\n(command cancelled)");
    } else if let Some(code) = message["exitCode"].as_f64().filter(|code| *code != 0.0) {
        text.push_str("\n\nCommand exited with code ");
        text.push_str(ryu_js::Buffer::new().format(code));
    }
    if message["truncated"] == true {
        text.push_str(&format!("\n\n[{}]", bash_truncation_note(message)));
    }
    text
}

pub fn convert_to_llm(messages: &[AgentMessage]) -> Vec<AgentMessage> {
    messages
        .iter()
        .filter_map(|message| {
            let content = match message["role"].as_str()? {
                "system" | "user" | "developer" | "assistant" | "toolResult" => {
                    return Some(message.clone());
                }
                HOST_CONTEXT_ROLE => {
                    return Some(AgentMessage::new(json!({
                        "role": "developer",
                        "content": message["content"],
                        "timestamp": message["timestamp"],
                        "hostContext": true,
                    })));
                }
                "bashExecution" if message["excludeFromContext"] == true => return None,
                "bashExecution" => text_block(bash_execution_to_text(message)),
                "custom" => match message["content"].as_str() {
                    Some(text) => text_block(text),
                    None => message["content"].clone(),
                },
                "branchSummary" => text_block(format!(
                    "{BRANCH_SUMMARY_PREFIX}{}{BRANCH_SUMMARY_SUFFIX}",
                    message["summary"].as_str().unwrap_or_default()
                )),
                "compactionSummary" => text_block(format!(
                    "{COMPACTION_SUMMARY_PREFIX}{}{COMPACTION_SUMMARY_SUFFIX}",
                    message["summary"].as_str().unwrap_or_default()
                )),
                _ => return None,
            };
            Some(AgentMessage::new(json!({
                "role": "user", "content": content, "timestamp": message["timestamp"],
            })))
        })
        .collect()
}

pub(crate) fn text_block(text: impl Into<String>) -> Value {
    json!([{"type": "text", "text": text.into()}])
}

pub(crate) fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

pub(crate) fn timestamp_ms(timestamp: &str) -> Option<i64> {
    use chrono::{DateTime, NaiveDate, NaiveDateTime};

    DateTime::parse_from_rfc3339(timestamp)
        .or_else(|_| DateTime::parse_from_rfc2822(timestamp))
        .map(|date| date.timestamp_millis())
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .or_else(|| {
                    NaiveDate::parse_from_str(timestamp, "%Y-%m-%d")
                        .ok()?
                        .and_hms_opt(0, 0, 0)
                })
                .map(|date| date.and_utc().timestamp_millis())
        })
}

pub(crate) fn current_system_message(messages: &[AgentMessage]) -> Option<Value> {
    let mut text = Vec::new();
    let mut sections = Map::new();
    let mut tools = IndexMap::new();
    let mut found_timestamp = false;
    for message in messages
        .iter()
        .filter(|message| message["role"] == "system")
    {
        found_timestamp |= !message["timestamp"].is_null();
        let content = content_text(&message["content"], "\n");
        if !content.is_empty() {
            text.push(content);
        }
        if let Some(patches) = message["sections"].as_object() {
            for (name, value) in crate::utils::json::ordered(patches) {
                if value.is_null() {
                    sections.shift_remove(name);
                } else {
                    sections.insert(name.clone(), value.clone());
                }
            }
        }
        for tool in message["toolsRemoved"].as_array().into_iter().flatten() {
            tools.shift_remove(tool["name"].as_str().unwrap_or_default());
        }
        for tool in message["toolsAdded"].as_array().into_iter().flatten() {
            tools.insert(tool["name"].as_str().unwrap_or_default(), tool);
        }
    }
    if !found_timestamp && tools.is_empty() {
        return None;
    }
    let mut message = Map::from_iter([
        ("role".into(), json!("system")),
        ("content".into(), json!(text.join("\n\n"))),
    ]);
    if !sections.is_empty() {
        message.insert("sections".into(), Value::Object(sections));
    }
    if !tools.is_empty() {
        message.insert(
            "toolsAdded".into(),
            json!(tools.into_values().collect::<Vec<_>>()),
        );
    }
    message.insert("timestamp".into(), Value::Null);
    Some(Value::Object(message))
}

pub(crate) fn content_text(content: &Value, separator: &str) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .map(|block| block["text"].as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(separator)
}
