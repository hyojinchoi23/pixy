use super::image_resize_core::resize_image_in_process;
pub use super::image_resize_core::{ImageResizeOptions, ResizedImage};

/// Resize an image to fit within the specified max dimensions and encoded size.
/// Decoding, resizing, and encoding run on a blocking thread so they do not stall the async runtime.
pub async fn resize_image(
    input_bytes: Vec<u8>,
    mime_type: String,
    options: Option<ImageResizeOptions>,
) -> Option<ResizedImage> {
    tokio::task::spawn_blocking(move || {
        resize_image_in_process(&input_bytes, &mime_type, options.as_ref())
    })
    .await
    .ok()
    .flatten()
}

/// Format a dimension note for resized images, so the model can map coordinates back to the original.
pub fn format_dimension_note(result: &ResizedImage) -> Option<String> {
    if !result.was_resized {
        return None;
    }
    let scale = f64::from(result.original_width) / f64::from(result.width);
    Some(format!(
        "[Image: original {}x{}, displayed at {}x{}. Multiply coordinates by {scale:.2} to map to original image.]",
        result.original_width, result.original_height, result.width, result.height
    ))
}
