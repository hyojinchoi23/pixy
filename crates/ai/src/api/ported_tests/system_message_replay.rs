use serde_json::{Value, json};

use super::context;
use crate::types::Message;
use crate::utils::text::{get_system_message_text, render_system_message_update};
use crate::utils::transcript::{normalize_context, resolve_transcript, resolve_transcript_tools};

fn tool(name: &str, description: Option<&str>) -> Value {
    json!({
        "name": name,
        "description": description.map_or_else(|| format!("{name} tool"), str::to_owned),
        "parameters": {"type": "object", "properties": {}},
    })
}

fn transcript() -> crate::types::TranscriptContext {
    context(json!({"messages": [
        {
            "role": "system", "content": "base",
            "sections": {"a": "<a>1</a>", "b": "<b>1</b>"},
            "toolsAdded": [tool("first", None)], "timestamp": 10,
        },
        {"role": "user", "content": "hello", "timestamp": 11},
        {"role": "system", "content": "also do this", "timestamp": 12},
        {"role": "assistant", "content": [{"type": "text", "text": "ok"}], "api": "openai-responses",
            "provider": "openai", "model": "m",
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "stop", "timestamp": 13},
        {
            "role": "system", "content": "",
            "sections": {"a": "<a>2</a>", "b": null, "c": "<c>1</c>"},
            "toolsRemoved": [{"name": "first"}], "toolsAdded": [tool("second", None)],
            "timestamp": 14,
        },
    ]}))
}

fn head(context: &crate::types::TranscriptContext) -> Value {
    serde_json::to_value(&context.messages[0]).expect("head")
}

fn roles(context: &crate::types::TranscriptContext) -> Vec<String> {
    context
        .messages
        .iter()
        .map(|message| match message {
            Message::System(_) => "system",
            Message::User(_) => "user",
            Message::Developer(_) => "developer",
            Message::Assistant(_) => "assistant",
            Message::ToolResult(_) => "toolResult",
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn replays_content_sections_and_tools_into_one_leading_message() {
    let replayed = resolve_transcript(transcript(), false);
    let head = head(&replayed);
    assert_eq!(head["role"], "system");
    assert_eq!(head["content"], "base\n\nalso do this");
    assert_eq!(head["sections"], json!({"a": "<a>2</a>", "c": "<c>1</c>"}));
    assert_eq!(head["toolsAdded"], json!([tool("second", None)]));
    assert_eq!(head["timestamp"], 10);
    let Message::System(system) = &replayed.messages[0] else {
        panic!("system head");
    };
    assert_eq!(
        get_system_message_text(system),
        "base\n\nalso do this\n\n<a>2</a>\n\n<c>1</c>"
    );
}

#[test]
fn collapse_keeps_only_non_system_messages_after_the_replayed_head() {
    let collapsed = resolve_transcript(transcript(), false);
    assert_eq!(roles(&collapsed), ["system", "user", "assistant"]);
    let again = resolve_transcript(collapsed.clone(), false);
    assert_eq!(
        serde_json::to_value(&again.messages).expect("again"),
        serde_json::to_value(&collapsed.messages).expect("collapsed")
    );
}

#[test]
fn replay_of_a_transcript_without_system_messages_is_empty() {
    let context = context(json!({"messages": [{"role": "user", "content": "hi", "timestamp": 1}]}));
    let replayed = resolve_transcript(context.clone(), false);
    assert_eq!(roles(&replayed), ["user"]);
    assert_eq!(
        serde_json::to_value(&replayed.messages).expect("replayed"),
        serde_json::to_value(&context.messages).expect("context")
    );
}

#[test]
fn a_late_full_patch_on_a_transcript_without_a_leading_message_replays_as_the_prompt() {
    let context = context(json!({"messages": [
        {"role": "user", "content": "old session", "timestamp": 1},
        {"role": "system", "content": "", "sections": {"preamble": "You are Pixy."},
            "toolsAdded": [tool("x", None)], "timestamp": 2},
    ]}));
    let replayed = resolve_transcript(context, false);
    let Message::System(system) = &replayed.messages[0] else {
        panic!("system head");
    };
    assert_eq!(get_system_message_text(system), "You are Pixy.");
    assert_eq!(
        serde_json::to_value(&system.tools_added).expect("tools"),
        json!([tool("x", None)])
    );
}

#[test]
fn renders_complete_prompts_and_framed_updates() {
    let transcript = transcript();
    let (Message::System(leading), Message::System(update)) =
        (&transcript.messages[0], &transcript.messages[4])
    else {
        panic!("expected system messages");
    };
    assert_eq!(
        get_system_message_text(leading),
        "base\n\n<a>1</a>\n\n<b>1</b>"
    );
    assert_eq!(
        render_system_message_update(update),
        [
            "Updated system prompt section \"a\":\n\n<a>2</a>",
            "Removed system prompt section \"b\".",
            "Updated system prompt section \"c\":\n\n<c>1</c>",
        ]
        .join("\n\n")
    );
}

#[test]
fn normalizes_the_legacy_prompt_and_tool_fields_into_a_leading_system_message() {
    let messages: Vec<Message> =
        serde_json::from_value(json!([{"role": "user", "content": "hi", "timestamp": 1}]))
            .expect("messages");
    let value = |context: crate::types::TranscriptContext| {
        serde_json::to_value(&context.messages).expect("messages")
    };
    let plain = normalize_context(crate::types::Context {
        messages: messages.clone(),
        ..Default::default()
    });
    assert_eq!(
        value(plain),
        json!([{"role": "user", "content": "hi", "timestamp": 1}])
    );
    let empty = normalize_context(crate::types::Context {
        messages: messages.clone(),
        system_prompt: Some(String::new()),
        tools: vec![],
    });
    assert_eq!(
        value(empty),
        json!([{"role": "user", "content": "hi", "timestamp": 1}])
    );
    let with_tools = normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "be brief",
            "tools": [tool("a", None)],
            "messages": [{"role": "user", "content": "hi", "timestamp": 1}],
        }))
        .expect("context"),
    );
    let value = value(with_tools);
    assert_eq!(value[0]["role"], "system");
    assert_eq!(value[0]["content"], "be brief");
    assert_eq!(value[0]["toolsAdded"], json!([tool("a", None)]));
    assert_eq!(value[0]["timestamp"], 0);
    assert_eq!(value[1]["role"], "user");
}

#[test]
fn detects_non_additive_tool_history_and_redefinitions() {
    let folded = |messages: Value| {
        let context = context(json!({"messages": messages}));
        resolve_transcript_tools(&context.messages, true.into()).folded_system_messages
    };
    assert_eq!(
        folded(serde_json::to_value(&transcript().messages).expect("messages")),
        3
    );
    let additive = folded(json!([
        {"role": "system", "content": "", "toolsAdded": [tool("a", None)], "timestamp": 1},
        {"role": "system", "content": "", "toolsAdded": [tool("b", None)], "timestamp": 2},
    ]));
    assert_eq!(additive, 1);
    let redeclared = folded(json!([
        {"role": "system", "content": "", "toolsAdded": [tool("a", None)], "timestamp": 1},
        {"role": "system", "content": "", "toolsAdded": [tool("a", Some("changed"))], "timestamp": 2},
    ]));
    assert_eq!(redeclared, 2);
}
