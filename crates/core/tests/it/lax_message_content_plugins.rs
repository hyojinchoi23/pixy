use std::fs;

use pixy_agent::types::AgentMessage;
use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, faux_assistant_message, faux_tool_call},
    types::{Message, StopReason},
};
use pixy_core::core::{
    agent_session::{ExtensionBindings, PromptOptions},
    extensions::extension_factory,
    session_environment::SessionEnvironment,
};
use serde_json::json;

use crate::session_support::{Harness, HarnessOptions, create_harness, factory};

async fn harness_with_plugin(source: &str) -> (tempfile::TempDir, Harness) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin.js");
    fs::write(&path, source).unwrap();
    let load = extension_factory(path, SessionEnvironment::new("/work", "/home", |_| None));
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| load(api))],
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    (dir, harness)
}

#[tokio::test]
async fn normalizes_tool_results_from_untyped_tools_that_omit_content() {
    let (_dir, harness) = harness_with_plugin(
        r#"export default pixy => {
  pixy.registerTool({
    name: "web_search",
    label: "Web Search",
    description: "Custom tool that returns a result without content",
    parameters: { type: "object", properties: {} },
    execute: async () => ({ details: {} }),
  });
};"#,
    )
    .await;
    harness.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("web_search", json!({}), None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        faux_assistant_message("done", Default::default()).into(),
    ]);

    harness
        .session
        .prompt("search something", PromptOptions::default())
        .await
        .unwrap();

    let results: Vec<_> = harness
        .session
        .messages()
        .into_iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 1);
    assert!(results[0].content.is_empty());
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn normalizes_null_content_in_message_end_extension_replacements() {
    let (_dir, harness) = harness_with_plugin(
        r#"export default pixy => {
  pixy.on("message_end", async (event) => {
    if (event.message.role !== "assistant") return undefined;
    return { message: { ...event.message, content: null } };
  });
};"#,
    )
    .await;
    harness.set_responses(vec![
        faux_assistant_message("hello", Default::default()).into(),
    ]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();

    let assistants: Vec<_> = harness
        .session
        .messages()
        .into_iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(Message::Assistant(message)) => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(assistants.len(), 1);
    assert!(assistants[0].content.is_empty());
}
