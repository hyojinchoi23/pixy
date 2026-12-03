use std::{io::Cursor, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, Rgb, RgbImage};
use pixy_ai::types::{InputContent, Model};
use pixy_core::{
    cli::file_processor::process_file_arguments,
    core::{session_environment::SessionEnvironment, tools::read::create_read_tool_definition},
};
use serde_json::json;
use tempfile::TempDir;

use crate::tool_support::{ToolHarness, run_tool};

fn environment(dir: &TempDir) -> SessionEnvironment {
    SessionEnvironment::new(dir.path(), dir.path(), |_| None)
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    RgbImage::from_pixel(width, height, Rgb([200, 30, 30]))
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .unwrap();
    bytes
}

fn unreadable_png() -> Vec<u8> {
    let mut bytes = png(1, 1)[..33].to_vec();
    bytes.extend_from_slice(b"not an image body");
    bytes
}

fn dimensions(data: &str) -> (u32, u32) {
    let image = image::load_from_memory(&STANDARD.decode(data).unwrap()).unwrap();
    (image.width(), image.height())
}

fn model_with_resize_profile(resize: serde_json::Value) -> Arc<Model> {
    Arc::new(
        serde_json::from_value(json!({
            "id": "vision-model", "name": "Vision model", "api": "test", "provider": "test",
            "baseUrl": "https://example.com", "reasoning": false, "input": ["text", "image"],
            "inputLimits": {"images": {"resize": resize}},
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 1000, "maxTokens": 100,
        }))
        .unwrap(),
    )
}

#[tokio::test]
async fn read_tool_returns_text_only_output_when_auto_resize_cannot_produce_a_safe_image() {
    let dir = TempDir::new().unwrap();
    let image = dir.path().join("test.png");
    std::fs::write(&image, unreadable_png()).unwrap();
    let harness = ToolHarness::new(dir.path());
    let tool = harness.tool(create_read_tool_definition(None));

    let result = run_tool(&tool, json!({"path": image.to_string_lossy()}), None)
        .await
        .unwrap();

    let content: Vec<_> = result.content.iter().flatten().collect();
    assert_eq!(content.len(), 1);
    let InputContent::Text(block) = content[0] else {
        panic!("expected a text block");
    };
    assert!(block.text.contains("Image omitted"));
}

#[tokio::test]
async fn file_processor_omits_image_attachments_when_auto_resize_cannot_produce_a_safe_image() {
    let dir = TempDir::new().unwrap();
    let image = dir.path().join("test.png");
    std::fs::write(&image, unreadable_png()).unwrap();

    let result = process_file_arguments(
        &[image.to_string_lossy().into_owned()],
        &environment(&dir),
        true,
    )
    .await
    .unwrap();

    assert!(result.images.is_empty());
    assert!(result.text.contains("Image omitted"));
}

#[tokio::test]
async fn passes_the_current_model_resize_profile_to_the_read_tool() {
    let dir = TempDir::new().unwrap();
    let image = dir.path().join("test.png");
    std::fs::write(&image, png(100, 80)).unwrap();
    let harness = ToolHarness::new(dir.path());
    harness
        .bind_model(model_with_resize_profile(json!({
            "maxWidth": 40, "maxHeight": 1000, "maxBytes": 500000, "jpegQuality": 70
        })))
        .await;
    let tool = harness.tool(create_read_tool_definition(None));

    let result = run_tool(&tool, json!({"path": image.to_string_lossy()}), None)
        .await
        .unwrap();

    let data = result
        .content
        .iter()
        .flatten()
        .find_map(|block| match block {
            InputContent::Image(image) => Some(image.data.clone()),
            InputContent::Text(_) => None,
        })
        .unwrap();
    assert_eq!(dimensions(&data), (40, 32));
}

#[tokio::test]
async fn can_defer_resizing_file_attachments_until_prompt_dispatch() {
    let dir = TempDir::new().unwrap();
    let image = dir.path().join("test.png");
    std::fs::write(&image, png(4000, 20)).unwrap();

    let result = process_file_arguments(
        &[image.to_string_lossy().into_owned()],
        &environment(&dir),
        false,
    )
    .await
    .unwrap();

    assert_eq!(result.images.len(), 1);
    assert_eq!(dimensions(&result.images[0].data), (4000, 20));
}
