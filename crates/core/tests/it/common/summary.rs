use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use pixy_ai::types::{
    AssistantMessage, AssistantMessageEventStream, Model, SharedAssistantMessage,
    SimpleStreamOptions, StreamError, TranscriptContext,
};
use pixy_core::core::{
    compaction::{StreamFn, SummarizationOptions},
    messages::AgentMessage,
    session_manager::SessionEntry,
};
use serde_json::{Value, json};

pub fn mock_usage(input: i64, output: i64, cache_read: i64, cache_write: i64) -> Value {
    json!({
        "input": input, "output": output, "cacheRead": cache_read, "cacheWrite": cache_write,
        "totalTokens": input + output + cache_read + cache_write,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    })
}

pub fn user_message(text: &str) -> AgentMessage {
    AgentMessage::new(json!({"role": "user", "content": text, "timestamp": 1}))
}

pub fn assistant_json(text: &str, usage: Value) -> Value {
    json!({
        "role": "assistant", "content": [{"type": "text", "text": text}],
        "usage": usage, "stopReason": "stop", "timestamp": 1,
        "api": "anthropic-messages", "provider": "anthropic", "model": "claude-sonnet-4-5",
    })
}

pub fn assistant_message(text: &str) -> AgentMessage {
    AgentMessage::new(assistant_json(text, mock_usage(100, 50, 0, 0)))
}

pub fn assistant_message_with_usage(text: &str, usage: Value) -> AgentMessage {
    AgentMessage::new(assistant_json(text, usage))
}

pub fn model(reasoning: bool) -> Arc<Model> {
    Arc::new(
        serde_json::from_value(json!({
            "id": if reasoning { "reasoning-model" } else { "non-reasoning-model" },
            "name": "Test Model",
            "api": "anthropic-messages",
            "provider": "anthropic",
            "baseUrl": "https://api.anthropic.com",
            "reasoning": reasoning,
            "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 200000,
            "maxTokens": 8192,
        }))
        .unwrap(),
    )
}

pub fn summary_response(content: Value, stop_reason: &str) -> AssistantMessage {
    serde_json::from_value(json!({
        "content": content,
        "api": "anthropic-messages", "provider": "anthropic", "model": "claude-sonnet-4-5",
        "usage": mock_usage(10, 10, 0, 0),
        "stopReason": stop_reason, "timestamp": 1,
    }))
    .unwrap()
}

pub fn text_response(text: &str) -> AssistantMessage {
    summary_response(json!([{"type": "text", "text": text}]), "stop")
}

#[derive(Clone, Default)]
pub struct Requests(Arc<Mutex<Vec<(TranscriptContext, SimpleStreamOptions)>>>);

impl Requests {
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    pub fn options(&self, index: usize) -> SimpleStreamOptions {
        self.0.lock().unwrap()[index].1.clone()
    }

    pub fn context_json(&self, index: usize) -> String {
        serde_json::to_string(&self.0.lock().unwrap()[index].0.messages).unwrap()
    }
}

pub fn scripted_stream_fn(
    default: AssistantMessage,
    queued: Vec<AssistantMessage>,
) -> (StreamFn, Requests) {
    let requests = Requests::default();
    let recorded = requests.clone();
    let queue = Arc::new(Mutex::new(
        queued
            .into_iter()
            .collect::<std::collections::VecDeque<_>>(),
    ));
    let stream_fn: StreamFn = Arc::new(
        move |_model: Arc<Model>,
              context: TranscriptContext,
              options: SimpleStreamOptions|
              -> BoxFuture<'static, Result<AssistantMessageEventStream, StreamError>> {
            recorded.0.lock().unwrap().push((context, options));
            let message = queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| default.clone());
            Box::pin(async move {
                let (sender, stream) = AssistantMessageEventStream::channel();
                sender.end(SharedAssistantMessage::new(message));
                Ok(stream)
            })
        },
    );
    (stream_fn, requests)
}

pub fn options_with(stream_fn: StreamFn) -> SummarizationOptions {
    SummarizationOptions {
        api_key: Some("test-key".to_owned()),
        stream_fn: Some(stream_fn),
        ..Default::default()
    }
}

#[derive(Default)]
pub struct Chain {
    counter: usize,
    last_id: Option<String>,
}

impl Chain {
    pub fn push(&mut self, kind: &str, fields: Value) -> SessionEntry {
        let id = format!("test-id-{}", self.counter);
        self.counter += 1;
        let mut entry = json!({
            "type": kind, "id": id, "parentId": self.last_id,
            "timestamp": "2025-01-01T00:00:00.000Z",
        });
        entry
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        self.last_id = Some(id);
        Arc::new(entry)
    }

    pub fn message(&mut self, message: AgentMessage) -> SessionEntry {
        self.push("message", json!({"message": message.into_value()}))
    }

    pub fn message_value(&mut self, message: Value) -> SessionEntry {
        self.push("message", json!({"message": message}))
    }

    pub fn compaction(&mut self, summary: &str, first_kept_entry_id: &str) -> SessionEntry {
        self.push(
            "compaction",
            json!({"summary": summary, "firstKeptEntryId": first_kept_entry_id, "tokensBefore": 10000}),
        )
    }

    pub fn model_change(&mut self, provider: &str, model_id: &str) -> SessionEntry {
        self.push(
            "model_change",
            json!({"provider": provider, "modelId": model_id}),
        )
    }

    pub fn thinking_level(&mut self, level: &str) -> SessionEntry {
        self.push("thinking_level_change", json!({"thinkingLevel": level}))
    }

    pub fn custom_message(&mut self, content: &str) -> SessionEntry {
        self.push(
            "custom_message",
            json!({"customType": "test", "content": content, "display": true}),
        )
    }
}

pub fn id(entry: &SessionEntry) -> &str {
    entry["id"].as_str().unwrap()
}
