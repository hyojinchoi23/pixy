use image::{GrayImage, Luma};
use pixy_ai::types::{ImageContent, InputContent, TextContent};
use pixy_core::utils::tool_result_images::{
    NormalizeToolResultImagesOptions, normalize_tool_result_images,
};

use super::image_fixtures::{decode, png_dimensions, tiny_bmp_1x1_red_24bpp};
use base64::{Engine, engine::general_purpose::STANDARD};

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

fn grayscale_png(width: u32, height: u32) -> Vec<u8> {
    let image = GrayImage::from_fn(width, height, |_, y| Luma([(y % 256) as u8]));
    let mut output = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

fn image_block(bytes: &[u8], mime_type: &str) -> InputContent {
    InputContent::Image(ImageContent {
        data: STANDARD.encode(bytes),
        mime_type: mime_type.to_owned(),
    })
}

fn text(value: &str) -> InputContent {
    InputContent::Text(TextContent::from(value))
}

fn kinds(content: &[InputContent]) -> Vec<&'static str> {
    content
        .iter()
        .map(|block| match block {
            InputContent::Text(_) => "text",
            InputContent::Image(_) => "image",
        })
        .collect()
}

#[tokio::test]
async fn returns_the_original_array_when_there_are_no_image_blocks() {
    assert!(
        normalize_tool_result_images(&[text("no images here")], None)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn returns_the_original_array_when_images_are_already_within_limits() {
    let content = [
        text("screenshot"),
        InputContent::Image(ImageContent {
            data: TINY_PNG_BASE64.into(),
            mime_type: "image/png".into(),
        }),
    ];
    assert!(normalize_tool_result_images(&content, None).await.is_none());
}

#[tokio::test]
async fn resizes_oversized_images_and_reports_the_original_dimensions() {
    let content = [image_block(&grayscale_png(2400, 4800), "image/png")];
    let normalized = normalize_tool_result_images(&content, None).await.unwrap();
    assert_eq!(normalized.len(), 2);
    let InputContent::Image(image) = &normalized[0] else {
        panic!("first block should be an image");
    };
    let (width, height) = png_dimensions(&decode(&image.data));
    assert!(width <= 2000 && height <= 2000);
    let InputContent::Text(note) = &normalized[1] else {
        panic!("second block should be a note");
    };
    assert!(note.text.contains("original 2400x4800"));
}

#[tokio::test]
async fn leaves_oversized_images_alone_when_auto_resize_is_disabled() {
    let content = [image_block(&grayscale_png(2400, 4800), "image/png")];
    let options = NormalizeToolResultImagesOptions {
        auto_resize_images: Some(false),
        resize_options: None,
    };
    assert!(
        normalize_tool_result_images(&content, Some(&options))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn converts_unsupported_image_formats_even_when_auto_resize_is_disabled() {
    let content = [image_block(&tiny_bmp_1x1_red_24bpp(), "image/bmp")];
    let options = NormalizeToolResultImagesOptions {
        auto_resize_images: Some(false),
        resize_options: None,
    };
    let normalized = normalize_tool_result_images(&content, Some(&options))
        .await
        .unwrap();
    let InputContent::Image(image) = &normalized[0] else {
        panic!("first block should be an image");
    };
    assert_eq!(image.mime_type, "image/png");
    let InputContent::Text(note) = &normalized[1] else {
        panic!("second block should be a note");
    };
    assert_eq!(note.text, "[Image converted from image/bmp to image/png.]");
}

#[tokio::test]
async fn keeps_undecodable_images_instead_of_dropping_tool_output() {
    let content = [InputContent::Image(ImageContent {
        data: "bm90LWFuLWltYWdl".into(),
        mime_type: "image/png".into(),
    })];
    assert!(normalize_tool_result_images(&content, None).await.is_none());
}

#[tokio::test]
async fn preserves_surrounding_text_blocks_and_their_order() {
    let content = [
        text("before"),
        image_block(&grayscale_png(2400, 100), "image/png"),
        text("after"),
    ];
    let normalized = normalize_tool_result_images(&content, None).await.unwrap();
    assert_eq!(kinds(&normalized), ["text", "image", "text", "text"]);
    let InputContent::Text(before) = &normalized[0] else {
        panic!()
    };
    let InputContent::Text(after) = &normalized[3] else {
        panic!()
    };
    assert_eq!(
        (before.text.as_str(), after.text.as_str()),
        ("before", "after")
    );
}
