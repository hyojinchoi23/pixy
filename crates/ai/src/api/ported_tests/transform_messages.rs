use serde_json::{Value, json};

use super::model;
use crate::api::transform_messages::transform_messages_with;
use crate::types::{AssistantMessage, Message, Model};

fn kimi() -> Model {
    model(json!({
        "id": "moonshotai/Kimi-K3", "name": "Kimi K3", "provider": "sference",
        "baseUrl": "https://api.sference.com/v1", "reasoning": true,
        "input": ["text", "image"], "contextWindow": 1048576, "maxTokens": 32768,
    }))
}

fn usage() -> Value {
    json!({
        "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    })
}

fn assistant(model: &str, content: Value, stop: &str) -> Value {
    json!({
        "role": "assistant", "content": content, "api": "openai-completions",
        "provider": "sference", "model": model, "usage": usage(), "stopReason": stop, "timestamp": 1,
    })
}

fn messages(value: Value) -> Vec<Message> {
    serde_json::from_value(value).expect("messages")
}

fn assistants(result: &[Message]) -> Vec<AssistantMessage> {
    result
        .iter()
        .filter_map(|message| match message {
            Message::Assistant(message) => Some((**message).clone()),
            _ => None,
        })
        .collect()
}

fn content(message: &AssistantMessage) -> Value {
    serde_json::to_value(&message.content).expect("content")
}

fn identity(id: &str, _model: &Model, _source: &AssistantMessage) -> String {
    id.to_owned()
}

#[test]
fn does_not_send_another_model_s_readable_thinking_as_text() {
    let input = messages(json!([
        {"role": "user", "content": "Why does curl work but node fails?", "timestamp": 1},
        assistant("zai-org/GLM-5.3", json!([
            {"type": "thinking", "thinking": "The user asks about ECONNRESET. Candidates: proxy, IPv6, TLS.",
                "thinkingSignature": "reasoning_content"},
            {"type": "text", "text": "Let me check the TLS versions."},
            {"type": "toolCall", "id": "call_1", "name": "bash", "arguments": {"command": "curl -v"}},
        ]), "toolUse"),
        {"role": "toolResult", "toolCallId": "call_1", "toolName": "bash",
            "content": [{"type": "text", "text": "TLSv1.2"}], "isError": false, "timestamp": 1},
    ]));
    let result = transform_messages_with(&input, &kimi(), identity);
    let assistant = &assistants(&result)[0];
    assert_eq!(
        content(assistant),
        json!([
            {"type": "text", "text": "Let me check the TLS versions."},
            {"type": "toolCall", "id": "call_1", "name": "bash", "arguments": {"command": "curl -v"}},
        ])
    );
}

#[test]
fn keeps_thinking_only_from_the_target_model_when_models_alternate() {
    let thinking = |text: &str| json!({"type": "thinking", "thinking": text, "thinkingSignature": "reasoning_content"});
    let input = messages(json!([
        {"role": "user", "content": "1", "timestamp": 1},
        assistant("moonshotai/Kimi-K3", json!([thinking("kimi 1"), {"type": "text", "text": "a"}]), "stop"),
        {"role": "user", "content": "2", "timestamp": 1},
        assistant("zai-org/GLM-5.3", json!([thinking("glm 1"), {"type": "text", "text": "b"}]), "stop"),
        {"role": "user", "content": "3", "timestamp": 1},
        assistant("moonshotai/Kimi-K3", json!([thinking("kimi 2"), {"type": "text", "text": "c"}]), "stop"),
        {"role": "user", "content": "4", "timestamp": 1},
        assistant("zai-org/GLM-5.3", json!([thinking("glm 2"), {"type": "text", "text": "d"}]), "stop"),
        {"role": "user", "content": "hi", "timestamp": 1},
    ]));
    let result = transform_messages_with(&input, &kimi(), identity);
    let contents: Vec<Value> = assistants(&result).iter().map(content).collect();
    assert_eq!(
        contents,
        vec![
            json!([thinking("kimi 1"), {"type": "text", "text": "a"}]),
            json!([{"type": "text", "text": "b"}]),
            json!([thinking("kimi 2"), {"type": "text", "text": "c"}]),
            json!([{"type": "text", "text": "d"}]),
        ]
    );
}

fn copilot_claude() -> Model {
    model(json!({
        "id": "claude-sonnet-4.6", "name": "Claude Sonnet 4.6", "api": "anthropic-messages",
        "provider": "github-copilot", "baseUrl": "https://api.individual.githubcopilot.com",
        "reasoning": true, "input": ["text", "image"], "contextWindow": 128000, "maxTokens": 16000,
    }))
}

fn anthropic_id(id: &str, _model: &Model, _source: &AssistantMessage) -> String {
    id.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

fn copilot_assistant(content: Value) -> Value {
    json!({
        "role": "assistant", "content": content, "api": "openai-responses",
        "provider": "github-copilot", "model": "gpt-5", "usage": usage(),
        "stopReason": "toolUse", "timestamp": 1,
    })
}

#[test]
fn removes_thought_signature_from_tool_calls_when_migrating_between_models() {
    let input = messages(json!([
        {"role": "user", "content": "run a command", "timestamp": 1},
        copilot_assistant(json!([{
            "type": "toolCall", "id": "call_123", "name": "bash", "arguments": {"command": "ls"},
            "thoughtSignature": json!({"type": "reasoning.encrypted", "id": "call_123", "data": "encrypted"}).to_string(),
        }])),
        {"role": "toolResult", "toolCallId": "call_123", "toolName": "bash",
            "content": [{"type": "text", "text": "output"}], "isError": false, "timestamp": 1},
    ]));
    let result = transform_messages_with(&input, &copilot_claude(), anthropic_id);
    let content = content(&assistants(&result)[0]);
    assert!(
        content[0]
            .get("thoughtSignature")
            .is_none_or(Value::is_null),
        "{content}"
    );
}

#[test]
fn adds_synthetic_tool_results_for_trailing_orphaned_tool_calls() {
    let input = messages(json!([
        {"role": "user", "content": "read the file", "timestamp": 1},
        copilot_assistant(json!([
            {"type": "toolCall", "id": "call_123|fc_123", "name": "read", "arguments": {"path": "README.md"}},
        ])),
    ]));
    let result = transform_messages_with(&input, &copilot_claude(), anthropic_id);
    let last = serde_json::to_value(result.last().expect("last")).expect("last");
    assert_eq!(last["role"], "toolResult");
    assert_eq!(last["toolCallId"], "call_123_fc_123");
    assert_eq!(last["toolName"], "read");
    assert_eq!(last["isError"], true);
    assert_eq!(
        last["content"],
        json!([{"type": "text", "text": "No result provided"}])
    );
}

#[test]
fn adds_synthetic_results_only_for_trailing_tool_calls_that_are_still_missing_results() {
    let input = messages(json!([
        {"role": "user", "content": "run commands", "timestamp": 1},
        copilot_assistant(json!([
            {"type": "toolCall", "id": "call_1|fc_1", "name": "read", "arguments": {"path": "README.md"}},
            {"type": "toolCall", "id": "call_2|fc_2", "name": "bash", "arguments": {"command": "pwd"}},
        ])),
        {"role": "toolResult", "toolCallId": "call_1|fc_1", "toolName": "read",
            "content": [{"type": "text", "text": "done"}], "isError": false, "timestamp": 1},
    ]));
    let result = transform_messages_with(&input, &copilot_claude(), anthropic_id);
    let synthetic: Vec<Value> = result
        .iter()
        .map(|message| serde_json::to_value(message).expect("message"))
        .filter(|message| message["role"] == "toolResult" && message["isError"] == true)
        .collect();
    assert_eq!(synthetic.len(), 1);
    assert_eq!(synthetic[0]["toolCallId"], "call_2_fc_2");
    assert_eq!(synthetic[0]["toolName"], "bash");
    assert_eq!(
        synthetic[0]["content"],
        json!([{"type": "text", "text": "No result provided"}])
    );
}
