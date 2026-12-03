use std::sync::Arc;

use serde_json::{Value, json};

use crate::{
    session_resources::{SessionResources, ThreadState},
    types::{AssistantMessage, Message, Model, StreamError},
    utils::hash::short_hash,
};

use super::{messages::Conversion, request::Compat};

pub(super) fn prepare(
    resources: &SessionResources,
    model: &Model,
    session: &str,
    body: &Value,
) -> Option<Value> {
    let mut states = resources.threads();
    let messages = body["messages"].as_array()?;
    match states.get(session) {
        Some(ThreadState::Off) => None,
        Some(ThreadState::Reply {
            prefix_count,
            prefix_hash,
            reply_id,
        }) if messages.len() > *prefix_count
            && hash_prefix(model, body, &messages[..*prefix_count]) == *prefix_hash =>
        {
            let mut request = body.clone();
            if let Some(fields) = request.as_object_mut() {
                fields.shift_remove("system");
                fields.shift_remove("tools");
            }
            request["messages"] = json!(messages[*prefix_count..]);
            request["thread"] = json!({"type":"continue","previous_message_id":reply_id});
            states.shift_remove(session);
            Some(request)
        }
        _ => Some(create(body)),
    }
}

pub(super) fn create(body: &Value) -> Value {
    let mut request = body.clone();
    request["thread"] = json!({"type":"create"});
    request
}

pub(super) fn record(
    resources: &SessionResources,
    model: &Model,
    session: &str,
    body: &Value,
    output: &AssistantMessage,
    oauth: bool,
    compat: &Compat<'_>,
) -> Result<(), StreamError> {
    if let Some(reply_id) = output
        .response_id
        .as_ref()
        .filter(|_| output.response_model.is_none())
        && let Some(mut messages) = body["messages"].as_array().cloned()
    {
        let mut conversion = Conversion {
            oauth,
            compat,
            downgrade: false,
            managed_provider: None,
            native_tools: false,
            preferred_strict: false,
        };
        messages.extend(
            conversion
                .messages(model, &[Message::Assistant(Arc::new(output.clone()))], None)?
                .into_iter()
                .filter(|message| message["role"] == "assistant"),
        );
        resources.set_thread(
            session,
            ThreadState::Reply {
                prefix_count: messages.len(),
                prefix_hash: hash_prefix(model, body, &messages),
                reply_id: reply_id.clone(),
            },
        );
    }
    Ok(())
}

fn hash_prefix(model: &Model, body: &Value, messages: &[Value]) -> String {
    let settings = json!([
        model.provider,
        model.base_url,
        body["model"],
        body["system"],
        body["tools"],
        body["thinking"],
        body["output_config"],
        body["tool_choice"],
        body["betas"],
        body["fallbacks"],
    ]);
    let messages: Vec<_> = messages.iter().map(normalize).collect();
    short_hash(&format!("{settings}{}", json!(messages)))
}

fn normalize(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(key, _)| *key != "cache_control")
                .map(|(key, value)| {
                    let value = match (key.as_str(), value) {
                        ("content", Value::String(text)) => json!([{"type":"text","text":text}]),
                        _ => normalize(value),
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}
