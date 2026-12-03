use base64::{Engine, engine::general_purpose::STANDARD};

use super::{
    image_convert::convert_image_bytes_to_png,
    image_resize::{ImageResizeOptions, format_dimension_note, resize_image},
};

#[derive(Clone, Debug, Default)]
pub struct ProcessImageOptions {
    /// Whether to resize images to inline provider limits. Default: true
    pub auto_resize_images: Option<bool>,
    /// Optional resize overrides. Uses the resize defaults when omitted.
    pub resize_options: Option<ImageResizeOptions>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessImageResult {
    Ok {
        data: String,
        mime_type: String,
        hints: Vec<String>,
    },
    Failed {
        message: String,
    },
}

struct NormalizedImage {
    bytes: Vec<u8>,
    mime_type: String,
    converted_from: Option<String>,
}

fn base_mime_type(mime_type: &str) -> String {
    super::text::trim_js(mime_type.split(';').next().unwrap_or(mime_type)).to_lowercase()
}

fn normalize_supported_image_mime_type(mime_type: &str) -> Option<&'static str> {
    match base_mime_type(mime_type).as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

fn normalize_image(bytes: &[u8], mime_type: &str) -> Option<NormalizedImage> {
    if let Some(normalized) = normalize_supported_image_mime_type(mime_type) {
        return Some(NormalizedImage {
            bytes: bytes.to_vec(),
            mime_type: normalized.to_owned(),
            converted_from: None,
        });
    }
    let png = convert_image_bytes_to_png(bytes)?;
    Some(NormalizedImage {
        bytes: png,
        mime_type: "image/png".into(),
        converted_from: Some(base_mime_type(mime_type)),
    })
}

fn conversion_hint(from: Option<&str>, to: &str) -> Option<String> {
    let from = from.filter(|from| *from != to)?;
    Some(format!("[Image converted from {from} to {to}.]"))
}

pub async fn process_image(
    bytes: &[u8],
    mime_type: &str,
    options: Option<&ProcessImageOptions>,
) -> ProcessImageResult {
    let auto_resize_images = options.and_then(|o| o.auto_resize_images).unwrap_or(true);
    let Some(normalized) = normalize_image(bytes, mime_type) else {
        return ProcessImageResult::Failed {
            message: "[Image omitted: could not be converted to a supported inline image format.]"
                .into(),
        };
    };

    if auto_resize_images {
        let resized = resize_image(
            normalized.bytes.clone(),
            normalized.mime_type.clone(),
            options.and_then(|o| o.resize_options.clone()),
        )
        .await;
        let Some(resized) = resized else {
            return ProcessImageResult::Failed {
                message: "[Image omitted: could not be resized below the inline image size limit.]"
                    .into(),
            };
        };
        let mut hints = Vec::new();
        hints.extend(conversion_hint(
            normalized.converted_from.as_deref(),
            &resized.mime_type,
        ));
        hints.extend(format_dimension_note(&resized));
        return ProcessImageResult::Ok {
            data: resized.data,
            mime_type: resized.mime_type,
            hints,
        };
    }

    let hints: Vec<String> =
        conversion_hint(normalized.converted_from.as_deref(), &normalized.mime_type)
            .into_iter()
            .collect();
    ProcessImageResult::Ok {
        data: STANDARD.encode(&normalized.bytes),
        mime_type: normalized.mime_type,
        hints,
    }
}
