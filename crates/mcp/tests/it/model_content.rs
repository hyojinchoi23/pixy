use std::sync::{Arc, Mutex};

use pixy_mcp::model_content::{McpModelContentOptions, to_mcp_model_content};
use pixy_mcp::output_limit::{McpOutputSaver, SaveData};
use pixy_mcp::protocol::content::{CallToolResult, ContentBlock, LlmContent};
use serde_json::{Value, json};

fn block(value: Value) -> ContentBlock {
    serde_json::from_value(value).expect("content block")
}

fn link() -> ContentBlock {
    block(json!({
        "type": "resource_link",
        "uri": "docs://guide",
        "name": "guide",
        "title": "The Guide",
        "mimeType": "text/markdown",
        "size": 2048,
        "description": "How to use it",
    }))
}

fn pdf() -> ContentBlock {
    block(json!({
        "type": "resource",
        "resource": {"uri": "file:///r/report.pdf", "mimeType": "application/pdf", "blob": "JVBERg=="},
    }))
}

fn result(content: Vec<ContentBlock>) -> CallToolResult {
    CallToolResult {
        content,
        ..CallToolResult::default()
    }
}

fn llm(content: &[LlmContent]) -> Vec<Value> {
    content.iter().map(LlmContent::to_value).collect()
}

type Saved = Arc<Mutex<Vec<(SaveData, String)>>>;

fn saver(saved: &Saved, outcome: Result<Option<String>, String>) -> McpOutputSaver {
    let saved = saved.clone();
    Arc::new(move |data, extension| {
        saved.lock().expect("saved").push((data, extension.clone()));
        let outcome = outcome
            .clone()
            .map(|path| path.unwrap_or(format!("/tmp/saved{extension}")));
        Box::pin(async move { outcome })
    })
}

#[tokio::test]
async fn names_the_read_tool_in_resource_links_when_there_is_one() {
    let options = McpModelContentOptions {
        read_resource_tool: Some("read_mcp_resource".into()),
        ..McpModelContentOptions::default()
    };
    assert_eq!(
        llm(&to_mcp_model_content("docs", &result(vec![link()]), &options).await),
        vec![json!({
            "type": "text",
            "text": "[Resource docs://guide \"The Guide\" (text/markdown, 2.0KB): How to use it. Read it with read_mcp_resource (server \"docs\")]",
        })]
    );
    let plain = result(vec![block(
        json!({"type": "resource_link", "uri": "file:///a", "name": "a"}),
    )]);
    assert_eq!(
        llm(&to_mcp_model_content("docs", &plain, &McpModelContentOptions::default()).await),
        vec![json!({"type": "text", "text": "[Resource file:///a \"a\"]"})]
    );
}

#[tokio::test]
async fn saves_binary_resources_shows_text_blobs_as_text_and_keeps_images() {
    let saved: Saved = Arc::default();
    let options = McpModelContentOptions {
        save_output: Some(saver(&saved, Ok(None))),
        ..McpModelContentOptions::default()
    };
    let json_blob = "eyJhIjoxfQ==";
    let content = vec![
        pdf(),
        block(json!({
            "type": "resource",
            "resource": {"uri": "docs://data", "mimeType": "application/json; charset=utf-8", "blob": json_blob},
        })),
        block(json!({
            "type": "resource",
            "resource": {"uri": "docs://logo", "mimeType": "image/png", "blob": "AAAA"},
        })),
        block(json!({
            "type": "resource",
            "resource": {"uri": "docs://raw", "blob": "AAAA"},
        })),
    ];
    assert_eq!(
        llm(&to_mcp_model_content("docs", &result(content), &options).await),
        vec![
            json!({"type": "text", "text": "[Binary resource file:///r/report.pdf (application/pdf, 4B) saved to /tmp/saved.pdf]"}),
            json!({"type": "text", "text": "{\"a\":1}"}),
            json!({"type": "image", "data": "AAAA", "mimeType": "image/png"}),
            json!({"type": "text", "text": "[Binary resource docs://raw (unknown type, 3B) saved to /tmp/saved.bin]"}),
        ]
    );
    assert_eq!(
        *saved.lock().expect("saved"),
        vec![
            (SaveData::Bytes(b"%PDF".to_vec()), ".pdf".to_owned()),
            (SaveData::Bytes(vec![0, 0, 0]), ".bin".to_owned()),
        ]
    );
}

#[tokio::test]
async fn leaves_binary_resources_out_without_a_saver_and_says_why_when_saving_fails() {
    assert_eq!(
        llm(&to_mcp_model_content(
            "docs",
            &result(vec![pdf()]),
            &McpModelContentOptions::default()
        )
        .await),
        vec![
            json!({"type": "text", "text": "[binary resource file:///r/report.pdf (application/pdf) omitted]"})
        ]
    );
    let saved: Saved = Arc::default();
    let options = McpModelContentOptions {
        save_output: Some(saver(&saved, Err("disk full".into()))),
        ..McpModelContentOptions::default()
    };
    assert_eq!(
        llm(&to_mcp_model_content("docs", &result(vec![pdf()]), &options).await),
        vec![json!({
            "type": "text",
            "text": "[Binary resource file:///r/report.pdf (application/pdf, 4B) could not be saved: disk full]",
        })]
    );
}

#[tokio::test]
async fn shows_structured_content_as_json_when_there_are_no_content_blocks() {
    let structured = CallToolResult {
        structured_content: Some(json!([{"id": 1}])),
        ..CallToolResult::default()
    };
    assert_eq!(
        llm(&to_mcp_model_content("docs", &structured, &McpModelContentOptions::default()).await),
        vec![json!({"type": "text", "text": "[\n  {\n    \"id\": 1\n  }\n]"})]
    );
}
