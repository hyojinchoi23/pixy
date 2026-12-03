use base64::{Engine, engine::general_purpose::STANDARD};
use pixy_ai::types::InputContent;
use pixy_core::{
    cli::file_processor::process_file_arguments,
    core::{session_environment::SessionEnvironment, tools::read::create_read_tool_definition},
};
use serde_json::json;
use tempfile::TempDir;

use crate::tool_support::{ToolHarness, run_tool};

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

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

fn environment(dir: &TempDir) -> SessionEnvironment {
    SessionEnvironment::new(dir.path(), dir.path(), |_| None)
}

#[tokio::test]
async fn read_tool_always_reads_images_because_filtering_happens_at_the_convert_to_llm_layer() {
    let dir = TempDir::new().unwrap();
    let image = dir.path().join("test.png");
    std::fs::write(&image, STANDARD.decode(TINY_PNG_BASE64).unwrap()).unwrap();
    let harness = ToolHarness::new(dir.path());
    let tool = harness.tool(create_read_tool_definition(None));

    let result = run_tool(&tool, json!({"path": image.to_string_lossy()}), None)
        .await
        .unwrap();

    let content: Vec<_> = result.content.iter().flatten().collect();
    assert!(!content.is_empty());
    assert!(
        content
            .iter()
            .any(|block| matches!(block, InputContent::Image(_)))
    );
}

#[tokio::test]
async fn read_tool_reads_text_files_normally() {
    let dir = TempDir::new().unwrap();
    let text = dir.path().join("test.txt");
    std::fs::write(&text, "Hello, world!").unwrap();
    let harness = ToolHarness::new(dir.path());
    let tool = harness.tool(create_read_tool_definition(None));

    let result = run_tool(&tool, json!({"path": text.to_string_lossy()}), None)
        .await
        .unwrap();

    let content: Vec<_> = result.content.iter().flatten().collect();
    assert_eq!(content.len(), 1);
    let InputContent::Text(block) = content[0] else {
        panic!("expected a text block");
    };
    assert!(block.text.contains("Hello, world!"));
}

#[tokio::test]
async fn process_file_arguments_always_processes_images_because_filtering_happens_at_the_convert_to_llm_layer()
 {
    let dir = TempDir::new().unwrap();
    let image = dir.path().join("test.png");
    std::fs::write(&image, STANDARD.decode(TINY_PNG_BASE64).unwrap()).unwrap();

    let result = process_file_arguments(
        &[image.to_string_lossy().into_owned()],
        &environment(&dir),
        true,
    )
    .await
    .unwrap();

    assert_eq!(result.images.len(), 1);
}

#[tokio::test]
async fn process_file_arguments_processes_bmp_images_from_disk_as_png_attachments() {
    let dir = TempDir::new().unwrap();
    let image = dir.path().join("test.bmp");
    std::fs::write(&image, tiny_bmp()).unwrap();

    let result = process_file_arguments(
        &[image.to_string_lossy().into_owned()],
        &environment(&dir),
        true,
    )
    .await
    .unwrap();

    assert_eq!(result.images.len(), 1);
    assert_eq!(result.images[0].mime_type, "image/png");
    assert!(
        result
            .text
            .contains("[Image converted from image/bmp to image/png.]")
    );
}

#[tokio::test]
async fn process_file_arguments_processes_text_files_normally() {
    let dir = TempDir::new().unwrap();
    let text = dir.path().join("test.txt");
    std::fs::write(&text, "Hello, world!").unwrap();

    let result = process_file_arguments(
        &[text.to_string_lossy().into_owned()],
        &environment(&dir),
        true,
    )
    .await
    .unwrap();

    assert!(result.images.is_empty());
    assert!(result.text.contains("Hello, world!"));
}

#[tokio::test]
async fn process_file_arguments_reports_missing_files_and_skips_empty_ones() {
    let dir = TempDir::new().unwrap();
    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, "").unwrap();

    let skipped = process_file_arguments(
        &[empty.to_string_lossy().into_owned()],
        &environment(&dir),
        true,
    )
    .await
    .unwrap();
    assert!(skipped.text.is_empty());

    let missing = dir.path().join("missing.txt");
    let error = process_file_arguments(
        &[missing.to_string_lossy().into_owned()],
        &environment(&dir),
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("File not found: {}", missing.display())
    );
}
