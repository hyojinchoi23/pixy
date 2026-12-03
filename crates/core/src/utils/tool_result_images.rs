use pixy_ai::types::{ImageContent, InputContent, TextContent};

use super::{
    image_convert::decode_base64_lenient,
    image_process::{ProcessImageOptions, ProcessImageResult, process_image},
    image_resize::ImageResizeOptions,
};

pub type ToolResultContent = InputContent;

#[derive(Clone, Debug, Default)]
pub struct NormalizeToolResultImagesOptions {
    /// Whether oversized images are resized to inline provider limits. Default: true
    pub auto_resize_images: Option<bool>,
    /// Model-specific resize profile. Uses the conservative built-in defaults when omitted.
    pub resize_options: Option<ImageResizeOptions>,
}

/// Normalize image blocks returned by tool results.
///
/// Tools that produce images themselves hand back arbitrary base64 payloads that go straight into session
/// history and every later provider request. Oversized images make the provider reject the whole
/// conversation, so they are normalized once as they enter history.
///
/// Returns `None` when nothing changed so callers can skip rewriting the result.
pub async fn normalize_tool_result_images(
    content: &[ToolResultContent],
    options: Option<&NormalizeToolResultImagesOptions>,
) -> Option<Vec<ToolResultContent>> {
    if !content
        .iter()
        .any(|block| matches!(block, InputContent::Image(_)))
    {
        return None;
    }
    let process_options = ProcessImageOptions {
        auto_resize_images: Some(options.and_then(|o| o.auto_resize_images).unwrap_or(true)),
        resize_options: options.and_then(|o| o.resize_options.clone()),
    };
    let mut normalized: Vec<ToolResultContent> = Vec::new();
    let mut changed = false;
    for block in content {
        let InputContent::Image(image) = block else {
            normalized.push(block.clone());
            continue;
        };
        let processed = process_image(
            &decode_base64_lenient(&image.data),
            &image.mime_type,
            Some(&process_options),
        )
        .await;
        let ProcessImageResult::Ok {
            data,
            mime_type,
            hints,
        } = processed
        else {
            normalized.push(block.clone());
            continue;
        };
        if data == image.data && mime_type == image.mime_type && hints.is_empty() {
            normalized.push(block.clone());
            continue;
        }
        normalized.push(InputContent::Image(ImageContent { data, mime_type }));
        if !hints.is_empty() {
            normalized.push(InputContent::Text(TextContent::from(
                hints.join("\n").as_str(),
            )));
        }
        changed = true;
    }
    changed.then_some(normalized)
}
