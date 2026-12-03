use std::sync::Arc;

use pixy_ai::types::{Context, Model, Tool};
use serde_json::{Value, json};

use super::{builtin, capture_payload, hello, run, with};
use crate::provider_support::{assistant, context, message, model};

fn claude() -> Model {
    model(json!({
        "id": "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "name": "Claude Sonnet 4.5 (US)",
        "api": "bedrock-converse-stream",
        "provider": "amazon-bedrock",
        "baseUrl": "https://bedrock-runtime.us-east-1.amazonaws.com",
        "reasoning": true,
        "input": ["text", "image"],
        "cost": { "input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75 },
        "contextWindow": 200000,
        "maxTokens": 64000,
        "compat": { "supportsStrictMode": true },
    }))
}

fn nova() -> Model {
    model(json!({
        "id": "amazon.nova-lite-v1:0",
        "name": "Nova Lite",
        "api": "bedrock-converse-stream",
        "provider": "amazon-bedrock",
        "baseUrl": "https://bedrock-runtime.us-east-1.amazonaws.com",
        "reasoning": false,
        "input": ["text", "image"],
        "contextWindow": 200000,
        "maxTokens": 64000,
    }))
}

fn lookup(strict: &str) -> Arc<Tool> {
    Arc::new(
        serde_json::from_value(json!({
            "name": "lookup",
            "description": "Look up a value",
            "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
            "constrainedSampling": {"type": "json_schema", "strict": strict},
        }))
        .expect("tool"),
    )
}

fn assistant_turn(content: Value, stop: &str) -> pixy_ai::types::Message {
    let mut turn = assistant(
        "bedrock-converse-stream",
        "amazon-bedrock",
        &claude().id,
        content,
    );
    if let pixy_ai::types::Message::Assistant(inner) = &mut turn {
        Arc::make_mut(inner).stop_reason = serde_json::from_value(json!(stop)).expect("stop");
    }
    turn
}

#[tokio::test]
async fn gates_native_strict_tool_use_by_model_capability() {
    let ctx = |strict| {
        context(
            vec![message(json!({"role":"user","content":"Use the tool"}))],
            vec![lookup(strict)],
        )
    };
    let payload = capture_payload(&claude(), ctx("require"), |_| {}).await;
    assert_eq!(
        payload["toolConfig"]["tools"][0]["toolSpec"]["strict"],
        true
    );
    let nova_payload = capture_payload(&nova(), ctx("prefer"), |_| {}).await;
    assert!(
        nova_payload["toolConfig"]["tools"][0]["toolSpec"]
            .get("strict")
            .is_none()
    );
}

#[tokio::test]
async fn preserves_empty_property_names_in_streamed_tool_arguments() {
    let input = r#"{"path":"/workspace/foobar/file.js","edits":[{"oldText":"first","newText":"updated first"},{"oldText":"second","newText":"updated second","":""}]}"#;
    let script = crate::provider_support::Script::constant(move || {
        super::reply(vec![
            super::event("messageStart", json!({"role": "assistant"})),
            super::event(
                "contentBlockStart",
                json!({"contentBlockIndex": 0, "start": {"toolUse": {"toolUseId": "tool-1", "name": "edit"}}}),
            ),
            super::event(
                "contentBlockDelta",
                json!({"contentBlockIndex": 0, "delta": {"toolUse": {"input": input}}}),
            ),
            super::event("contentBlockStop", json!({"contentBlockIndex": 0})),
            super::event("messageStop", json!({"stopReason": "tool_use"})),
        ])
    });
    let (_, result) = run(&claude(), hello(), script, |_| {}).await;
    assert_eq!(
        result["content"][0],
        json!({
            "type": "toolCall", "id": "tool-1", "name": "edit",
            "arguments": {
                "path": "/workspace/foobar/file.js",
                "edits": [
                    {"oldText": "first", "newText": "updated first"},
                    {"oldText": "second", "newText": "updated second", "": ""},
                ],
            },
        })
    );
}

async fn messages_payload(messages: Vec<pixy_ai::types::Message>, model: &Model) -> Value {
    capture_payload(model, context(messages, vec![]), |_| {}).await
}

#[tokio::test]
async fn replaces_blank_user_string_content_with_a_placeholder() {
    let payload = messages_payload(
        vec![message(json!({"role":"user","content":"   "}))],
        &claude(),
    )
    .await;
    assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        payload["messages"][0]["content"],
        json!([{"text": "<empty>"}])
    );
}

#[tokio::test]
async fn filters_blank_user_text_blocks_when_other_content_remains() {
    let payload = messages_payload(
        vec![message(json!({"role":"user","content":[
            {"type":"text","text":""},{"type":"text","text":"hello"},
        ]}))],
        &claude(),
    )
    .await;
    assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        payload["messages"][0]["content"],
        json!([{"text": "hello"}])
    );
}

#[tokio::test]
async fn replaces_blank_tool_result_content_with_a_placeholder() {
    let payload = messages_payload(
        vec![message(json!({
            "role":"toolResult","toolCallId":"tool-1","toolName":"tool",
            "content":[{"type":"text","text":""}],"isError":false,
        }))],
        &claude(),
    )
    .await;
    assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        payload["messages"][0]["content"][0]["toolResult"]["content"],
        json!([{"text": "<empty>"}])
    );
}

#[tokio::test]
async fn moves_images_of_error_tool_results_after_the_tool_results() {
    let messages = vec![
        assistant_turn(
            json!([
                {"type":"toolCall","id":"call-1","name":"codemode","arguments":{}},
                {"type":"toolCall","id":"call-2","name":"read","arguments":{}},
            ]),
            "toolUse",
        ),
        message(json!({
            "role":"toolResult","toolCallId":"call-1","toolName":"codemode",
            "content":[
                {"type":"text","text":"Script failed"},
                {"type":"image","data":"AAAA","mimeType":"image/png"},
                {"type":"text","text":"Script error"},
            ],
            "isError":true,
        })),
        message(json!({
            "role":"toolResult","toolCallId":"call-2","toolName":"read",
            "content":[{"type":"image","data":"BBBB","mimeType":"image/png"}],
            "isError":false,
        })),
    ];
    let payload = messages_payload(messages, &claude()).await;
    let content = payload["messages"][1]["content"]
        .as_array()
        .expect("content");
    assert_eq!(content.len(), 4);
    assert_eq!(
        content[0]["toolResult"],
        json!({
            "toolUseId": "call-1",
            "content": [
                {"text": "Script failed"},
                {"text": "(image attached after the tool results)"},
                {"text": "Script error"},
            ],
            "status": "error",
        })
    );
    assert_eq!(content[1]["toolResult"]["status"], "success");
    assert_eq!(
        content[1]["toolResult"]["content"][0]["image"]["format"],
        "png"
    );
    assert_eq!(
        content[2],
        json!({"text": "Images from the error result of tool call call-1 (codemode):"})
    );
    assert_eq!(content[3]["image"]["format"], "png");
    assert_eq!(content[3]["image"]["source"]["bytes"], "AAAA");
}

#[tokio::test]
async fn keeps_images_in_error_tool_results_for_non_claude_models() {
    let payload = messages_payload(
        vec![message(json!({
            "role":"toolResult","toolCallId":"call-1","toolName":"codemode",
            "content":[
                {"type":"text","text":"Script failed"},
                {"type":"image","data":"AAAA","mimeType":"image/png"},
            ],
            "isError":true,
        }))],
        &nova(),
    )
    .await;
    let result = &payload["messages"][0]["content"][0]["toolResult"];
    assert_eq!(result["status"], "error");
    assert_eq!(result["content"][0], json!({"text": "Script failed"}));
    assert_eq!(result["content"][1]["image"]["format"], "png");
    assert_eq!(
        payload["messages"][0]["content"].as_array().map(Vec::len),
        Some(1)
    );
}

#[tokio::test]
async fn removes_empty_property_names_only_from_replayed_bedrock_input() {
    let arguments = json!({
        "path": "/workspace/foobar/file.js",
        "edits": [
            {"oldText": "first", "newText": "updated first"},
            {"oldText": "second", "newText": "updated second", "": ""},
        ],
    });
    let messages = vec![
        assistant_turn(
            json!([{"type":"toolCall","id":"tool-1","name":"edit","arguments":arguments}]),
            "toolUse",
        ),
        message(json!({
            "role":"toolResult","toolCallId":"tool-1","toolName":"edit",
            "content":[{"type":"text","text":"done"}],"isError":false,
        })),
        message(json!({"role":"user","content":"Continue"})),
    ];
    let ctx = context(messages, vec![]);
    let payload = capture_payload(&claude(), ctx.clone(), |_| {}).await;
    assert_eq!(
        payload["messages"][0]["content"][0]["toolUse"]["input"],
        json!({
            "path": "/workspace/foobar/file.js",
            "edits": [
                {"oldText": "first", "newText": "updated first"},
                {"oldText": "second", "newText": "updated second"},
            ],
        })
    );
    let pixy_ai::types::Message::Assistant(original) = &ctx.messages[0] else {
        panic!("assistant message");
    };
    let pixy_ai::types::AssistantContent::ToolCall(call) = &original.content[0] else {
        panic!("tool call");
    };
    assert_eq!(call.arguments["edits"][1][""], "");
}

fn tool_turn(model: &Model) -> Vec<pixy_ai::types::Message> {
    vec![
        message(json!({"role":"user","content":"Read the file"})),
        assistant(
            "bedrock-converse-stream",
            "amazon-bedrock",
            &model.id,
            json!([
                {"type":"thinking","thinking":"I should read it."},
                {"type":"toolCall","id":"tool-1","name":"read","arguments":{"path":"a.txt"}},
            ]),
        ),
        message(json!({
            "role":"toolResult","toolCallId":"tool-1","toolName":"read",
            "content":[{"type":"text","text":"hello"}],"isError":false,
        })),
    ]
}

#[tokio::test]
async fn sends_earlier_reasoning_back_by_default() {
    let mut reasoning = nova();
    reasoning.reasoning = true;
    let payload = messages_payload(tool_turn(&reasoning), &reasoning).await;
    assert_eq!(
        payload["messages"][1]["content"],
        json!([
            {"reasoningContent": {"reasoningText": {"text": "I should read it."}}},
            {"toolUse": {"toolUseId": "tool-1", "name": "read", "input": {"path": "a.txt"}}},
        ])
    );
}

#[tokio::test]
async fn drops_earlier_reasoning_for_kimi_k3_models() {
    for id in ["global.moonshotai.kimi-k3", "us.moonshotai.kimi-k3.1"] {
        let model = builtin(id);
        assert_eq!(
            model
                .compat
                .as_ref()
                .and_then(|compat| compat.supports_reasoning_replay),
            Some(false),
            "{id}"
        );
        let payload = messages_payload(tool_turn(&model), &model).await;
        assert_eq!(
            payload["messages"][1]["content"],
            json!([{"toolUse": {"toolUseId": "tool-1", "name": "read", "input": {"path": "a.txt"}}}]),
            "{id}"
        );
    }
}

#[tokio::test]
async fn replays_redacted_reasoning_as_reasoning_content_redacted_content() {
    let gpt = gpt_model();
    let bytes = "AQIDBAUGBwgJCg==";
    let messages = vec![
        message(json!({"role":"user","content":"hello"})),
        assistant(
            "bedrock-converse-stream",
            "amazon-bedrock",
            &gpt.id,
            json!([
                {"type":"thinking","thinking":"","thinkingSignature":bytes,"redacted":true},
                {"type":"text","text":"done"},
            ]),
        ),
        message(json!({"role":"user","content":"continue"})),
    ];
    let payload = messages_payload(messages, &gpt).await;
    let assistant_message = payload["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message["role"] == "assistant")
        })
        .expect("assistant");
    assert_eq!(
        assistant_message["content"],
        json!([{"reasoningContent": {"redactedContent": bytes}}, {"text": "done"}])
    );
}

#[tokio::test]
async fn replays_redacted_reasoning_before_the_tool_use_block_it_belongs_to() {
    let gpt = gpt_model();
    let bytes = "AQIDBAUGBwgJCg==";
    let messages = vec![
        message(json!({"role":"user","content":"read the file"})),
        assistant(
            "bedrock-converse-stream",
            "amazon-bedrock",
            &gpt.id,
            json!([
                {"type":"thinking","thinking":"","thinkingSignature":bytes,"redacted":true},
                {"type":"toolCall","id":"tool-1","name":"read","arguments":{"path":"/tmp/a.txt"}},
            ]),
        ),
        message(json!({
            "role":"toolResult","toolCallId":"tool-1","toolName":"read",
            "content":[{"type":"text","text":"file body"}],"isError":false,
        })),
    ];
    let payload = messages_payload(messages, &gpt).await;
    let assistant_message = payload["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message["role"] == "assistant")
        })
        .expect("assistant");
    assert_eq!(
        assistant_message["content"],
        json!([
            {"reasoningContent": {"redactedContent": bytes}},
            {"toolUse": {"toolUseId": "tool-1", "name": "read", "input": {"path": "/tmp/a.txt"}}},
        ])
    );
}

pub fn gpt_model() -> Model {
    model(json!({
        "id": "global.openai.gpt-5.6-terra",
        "name": "GPT-5.6 Terra (Global)",
        "api": "bedrock-converse-stream",
        "provider": "amazon-bedrock",
        "baseUrl": "https://bedrock-runtime.ap-northeast-1.amazonaws.com",
        "reasoning": true,
        "input": ["text"],
        "cost": { "input": 1.25, "output": 10, "cacheRead": 0.125, "cacheWrite": 0 },
        "contextWindow": 400000,
        "maxTokens": 128000,
    }))
}

#[tokio::test]
async fn sends_inference_config_system_prompt_and_cache_points_for_claude() {
    let ctx = pixy_ai::utils::transcript::normalize_context(Context {
        messages: vec![message(json!({"role":"user","content":"Hello"}))],
        system_prompt: Some("You are helpful.".into()),
        tools: vec![],
    });
    let base = builtin("global.anthropic.claude-opus-4-6-v1");
    let model = with(
        &base,
        "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/my-profile",
        "Claude Sonnet 4.6",
    );
    let payload = capture_payload(&model, ctx, |options| {
        options.stream.cache_retention = None;
        options.stream.max_tokens = Some(321);
    })
    .await;
    assert_eq!(payload["system"].as_array().map(Vec::len), Some(2));
    assert!(payload["system"][1].get("cachePoint").is_some());
    let messages = payload["messages"].as_array().expect("messages");
    let last = messages[messages.len() - 1]["content"]
        .as_array()
        .expect("content");
    assert!(last[last.len() - 1].get("cachePoint").is_some());
    assert_eq!(payload["inferenceConfig"], json!({"maxTokens": 321}));
}
