use std::{path::Path, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use pixy_agent::types::AgentToolResult;
use pixy_ai::types::{InputContent, Model};
use pixy_core::core::tools::read::create_read_tool_definition;
use regex::Regex;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::tool_support::{ToolHarness, run_tool, run_tool_error, text_output};

const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGD4DwABBAEAX+XDSwAAAABJRU5ErkJggg==";

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn numbered_lines(count: usize) -> String {
    (1..=count)
        .map(|index| format!("Line {index}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn tiny_bmp() -> Vec<u8> {
    let mut buffer = vec![0u8; 58];
    buffer[..2].copy_from_slice(b"BM");
    buffer[2..6].copy_from_slice(&58u32.to_le_bytes());
    buffer[10..14].copy_from_slice(&54u32.to_le_bytes());
    buffer[14..18].copy_from_slice(&40u32.to_le_bytes());
    buffer[18..22].copy_from_slice(&1i32.to_le_bytes());
    buffer[22..26].copy_from_slice(&1i32.to_le_bytes());
    buffer[26..28].copy_from_slice(&1u16.to_le_bytes());
    buffer[28..30].copy_from_slice(&24u16.to_le_bytes());
    buffer[34..38].copy_from_slice(&4u32.to_le_bytes());
    buffer[56] = 0xff;
    buffer
}

struct Fixture {
    dir: TempDir,
    harness: ToolHarness,
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let harness = ToolHarness::new(dir.path());
    Fixture { dir, harness }
}

impl Fixture {
    fn file(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        path_text(&path)
    }

    async fn read(&self, args: Value) -> AgentToolResult {
        let tool = self.harness.tool(create_read_tool_definition(None));
        run_tool(&tool, args, None).await.unwrap()
    }

    async fn read_error(&self, args: Value) -> String {
        let tool = self.harness.tool(create_read_tool_definition(None));
        run_tool_error(&tool, args).await
    }
}

fn image_block(result: &AgentToolResult) -> Option<(String, String)> {
    result
        .content
        .iter()
        .flatten()
        .find_map(|block| match block {
            InputContent::Image(image) => Some((image.mime_type.clone(), image.data.clone())),
            InputContent::Text(_) => None,
        })
}

#[tokio::test]
async fn reads_file_contents_that_fit_within_limits() {
    let fixture = fixture();
    let content = "Hello, world!\nLine 2\nLine 3";
    let file = fixture.file("test.txt", content);

    let result = fixture.read(json!({"path": file})).await;

    let expected = "1|Hello, world!\n2|Line 2\n3|Line 3";
    assert_eq!(text_output(&result), expected);
    assert!(!text_output(&result).contains("Use offset="));
    assert!(result.details.is_none());
    assert_eq!(result.structured_content, Some(json!(content)));
}

#[tokio::test]
async fn handles_non_existent_files() {
    let fixture = fixture();
    let file = path_text(&fixture.dir.path().join("nonexistent.txt"));

    let error = fixture.read_error(json!({"path": file})).await;

    assert!(Regex::new("(?i)ENOENT|not found").unwrap().is_match(&error));
}

#[tokio::test]
async fn truncates_files_exceeding_line_limit() {
    let fixture = fixture();
    let file = fixture.file("large.txt", numbered_lines(2500));

    let output = text_output(&fixture.read(json!({"path": file})).await);

    assert!(output.contains("Line 1"));
    assert!(output.contains("Line 2000"));
    assert!(!output.contains("Line 2001"));
    assert!(output.contains("[Showing lines 1-2000 of 2500. Use offset=2001 to continue.]"));
}

#[tokio::test]
async fn truncates_when_byte_limit_exceeded() {
    let fixture = fixture();
    let content = (1..=500)
        .map(|index| format!("Line {index}: {}", "x".repeat(200)))
        .collect::<Vec<_>>()
        .join("\n");
    let file = fixture.file("large-bytes.txt", content);

    let output = text_output(&fixture.read(json!({"path": file})).await);

    assert!(output.contains("Line 1:"));
    assert!(
        Regex::new(r"\[Showing lines 1-\d+ of 500 \(.* limit\)\. Use offset=\d+ to continue\.\]")
            .unwrap()
            .is_match(&output)
    );
}

#[tokio::test]
async fn handles_offset_parameter() {
    let fixture = fixture();
    let file = fixture.file("offset-test.txt", numbered_lines(100));

    let output = text_output(&fixture.read(json!({"path": file, "offset": 51})).await);

    assert!(!output.contains("Line 50"));
    assert!(output.contains("Line 51"));
    assert!(output.contains("Line 100"));
    assert!(!output.contains("Use offset="));
}

#[tokio::test]
async fn handles_limit_parameter() {
    let fixture = fixture();
    let file = fixture.file("limit-test.txt", numbered_lines(100));

    let output = text_output(&fixture.read(json!({"path": file, "limit": 10})).await);

    assert!(output.contains("Line 1"));
    assert!(output.contains("Line 10"));
    assert!(!output.contains("Line 11"));
    assert!(output.contains("[90 more lines in file. Use offset=11 to continue.]"));
}

#[tokio::test]
async fn handles_offset_and_limit_together() {
    let fixture = fixture();
    let file = fixture.file("offset-limit-test.txt", numbered_lines(100));

    let output = text_output(
        &fixture
            .read(json!({"path": file, "offset": 41, "limit": 20}))
            .await,
    );

    assert!(!output.contains("Line 40"));
    assert!(output.contains("Line 41"));
    assert!(output.contains("Line 60"));
    assert!(!output.contains("Line 61"));
    assert!(output.contains("[40 more lines in file. Use offset=61 to continue.]"));
}

#[tokio::test]
async fn shows_error_when_offset_is_beyond_file_length() {
    let fixture = fixture();
    let file = fixture.file("short.txt", "Line 1\nLine 2\nLine 3");

    let error = fixture
        .read_error(json!({"path": file, "offset": 100}))
        .await;

    assert!(error.contains("Offset 100 is beyond end of file (3 lines total)"));
}

#[tokio::test]
async fn includes_truncation_details_when_truncated() {
    let fixture = fixture();
    let file = fixture.file("large-file.txt", numbered_lines(2500));

    let result = fixture.read(json!({"path": file})).await;

    let details = result.details.unwrap();
    let truncation = &details["truncation"];
    assert_eq!(truncation["truncated"], json!(true));
    assert_eq!(truncation["truncatedBy"], json!("lines"));
    assert_eq!(truncation["totalLines"], json!(2500));
    assert_eq!(truncation["outputLines"], json!(2000));
}

#[tokio::test]
async fn detects_image_mime_type_from_file_magic_not_extension() {
    let fixture = fixture();
    let file = fixture.file("image.txt", STANDARD.decode(PNG_1X1).unwrap());

    let result = fixture.read(json!({"path": file})).await;

    assert!(matches!(
        result.content.as_ref().unwrap()[0],
        InputContent::Text(_)
    ));
    assert!(text_output(&result).contains("Read image file [image/png]"));
    let (mime_type, data) = image_block(&result).unwrap();
    assert_eq!(mime_type, "image/png");
    assert!(!data.is_empty());
    assert_eq!(
        result.structured_content,
        Some(json!({
            "type": "image",
            "data": data,
            "mimeType": "image/png",
            "note": text_output(&result),
        }))
    );
}

#[tokio::test]
async fn keeps_a_text_only_models_image_warning_out_of_what_the_model_gets() {
    let fixture = fixture();
    let model: Arc<Model> = Arc::new(
        serde_json::from_value(json!({
            "id": "text-only", "name": "text-only", "provider": "probe-provider", "api": "openai-completions",
            "baseUrl": "https://example.invalid", "reasoning": false, "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 128000, "maxTokens": 8192,
        }))
        .unwrap(),
    );
    fixture.harness.bind_model(model).await;
    let file = fixture.file("text-model.png", STANDARD.decode(PNG_1X1).unwrap());

    let result = fixture.read(json!({"path": file})).await;

    assert_eq!(text_output(&result), "Read image file [image/png]");
    assert!(image_block(&result).is_some());
    assert_eq!(
        result.details,
        Some(json!({"imageUnsupportedByModel": "text-only"}))
    );
}

#[tokio::test]
async fn reads_bmp_files_from_disk_as_png_image_attachments() {
    let fixture = fixture();
    let file = fixture.file("image.bmp", tiny_bmp());

    let result = fixture.read(json!({"path": file})).await;

    assert!(matches!(
        result.content.as_ref().unwrap()[0],
        InputContent::Text(_)
    ));
    let output = text_output(&result);
    assert!(output.contains("Read image file [image/png]"));
    assert!(output.contains("[Image converted from image/bmp to image/png.]"));
    let (mime_type, data) = image_block(&result).unwrap();
    assert_eq!(mime_type, "image/png");
    assert_eq!(STANDARD.decode(data).unwrap()[0], 0x89);
}

#[tokio::test]
async fn treats_files_with_image_extension_but_non_image_content_as_text() {
    let fixture = fixture();
    let file = fixture.file("not-an-image.png", "definitely not a png");

    let result = fixture.read(json!({"path": file})).await;

    assert!(text_output(&result).contains("definitely not a png"));
    assert!(image_block(&result).is_none());
}

#[tokio::test]
async fn read_uses_the_session_cwd() {
    let fixture = fixture();
    fixture.file("ctx-cwd-read.txt", "hello from ctx.cwd");

    let result = fixture.read(json!({"path": "ctx-cwd-read.txt"})).await;

    assert!(text_output(&result).contains("hello from ctx.cwd"));
}

#[tokio::test]
async fn line_numbers_use_source_offsets_and_leave_continuations_unchanged() {
    let fixture = fixture();
    let path = fixture.file("numbered.txt", "first\nsecond\n\nfourth\nlast");
    let result = fixture
        .read(json!({"path": path, "offset": 2, "limit": 3}))
        .await;
    let expected = "2|second\n3|\n4|fourth\n\n[1 more lines in file. Use offset=5 to continue.]";
    assert_eq!(text_output(&result), expected);
    assert_eq!(
        result.structured_content,
        Some(json!(
            "second\n\nfourth\n\n[1 more lines in file. Use offset=5 to continue.]"
        ))
    );

    let blank = fixture
        .read(json!({"path": path, "offset": 3, "limit": 1}))
        .await;
    assert_eq!(
        text_output(&blank),
        "3|\n\n[2 more lines in file. Use offset=4 to continue.]"
    );
}

#[tokio::test]
async fn line_numbers_leave_image_attachments_and_their_notes_unchanged() {
    let fixture = fixture();
    let path = fixture.file("image.png", STANDARD.decode(PNG_1X1).unwrap());
    let result = fixture.read(json!({"path": path})).await;

    let note = "Read image file [image/png]";
    assert_eq!(text_output(&result), note);
    let (mime_type, data) = image_block(&result).unwrap();
    assert_eq!(mime_type, "image/png");
    assert_eq!(
        result.structured_content,
        Some(json!({"type": "image", "data": data, "mimeType": mime_type, "note": note}))
    );
}
