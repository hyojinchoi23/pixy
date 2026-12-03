use pixy_mcp::protocol::content::{CallToolResult, ContentBlock, LlmContent, to_llm_content};
use serde_json::{Value, json};

fn blocks(values: Vec<Value>) -> Vec<ContentBlock> {
    values
        .into_iter()
        .map(|value| serde_json::from_value(value).expect("content block"))
        .collect()
}

fn llm(content: &[LlmContent]) -> Vec<Value> {
    content.iter().map(LlmContent::to_value).collect()
}

#[test]
fn passes_text_and_images_through_and_replaces_other_blocks_with_text() {
    let content = blocks(vec![
        json!({"type": "text", "text": "hello", "annotations": {"priority": 1}}),
        json!({"type": "image", "data": "aW1n", "mimeType": "image/png", "_meta": {"x": 1}}),
        json!({"type": "audio", "data": "YXVk", "mimeType": "audio/wav"}),
        json!({"type": "resource_link", "uri": "file:///a.txt", "name": "a.txt"}),
        json!({"type": "resource", "resource": {"uri": "file:///b.txt", "text": "inline"}}),
        json!({"type": "resource", "resource": {"uri": "file:///c.png", "mimeType": "image/png", "blob": "Yw=="}}),
        json!({"type": "resource", "resource": {"uri": "file:///d.bin", "blob": "ZA=="}}),
    ]);
    let result = to_llm_content(&CallToolResult {
        content,
        ..CallToolResult::default()
    });
    assert_eq!(
        llm(&result),
        vec![
            json!({"type": "text", "text": "hello"}),
            json!({"type": "image", "data": "aW1n", "mimeType": "image/png"}),
            json!({"type": "text", "text": "[audio audio/wav omitted]"}),
            json!({"type": "text", "text": "a.txt: file:///a.txt"}),
            json!({"type": "text", "text": "inline"}),
            json!({"type": "image", "data": "Yw==", "mimeType": "image/png"}),
            json!({"type": "text", "text": "[binary resource file:///d.bin (unknown type) omitted]"}),
        ]
    );
}

#[test]
fn falls_back_to_the_structured_content_as_json_when_there_are_no_blocks() {
    let structured = |value: Value| {
        llm(&to_llm_content(&CallToolResult {
            structured_content: Some(value),
            ..CallToolResult::default()
        }))
    };
    assert_eq!(
        structured(json!([1, 2])),
        vec![json!({"type": "text", "text": "[\n  1,\n  2\n]"})]
    );
    assert_eq!(
        structured(Value::Null),
        vec![json!({"type": "text", "text": "null"})]
    );
    assert_eq!(
        structured(json!({"n": 1})),
        vec![json!({"type": "text", "text": "{\n  \"n\": 1\n}"})]
    );
    let with_text = to_llm_content(&CallToolResult {
        content: vec![ContentBlock::text("n=1")],
        structured_content: Some(json!({"n": 1})),
        ..CallToolResult::default()
    });
    assert_eq!(
        llm(&with_text),
        vec![json!({"type": "text", "text": "n=1"})]
    );
}
