use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;

use super::{exif_orientation::apply_exif_orientation, photon::PhotonImage};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImageResizeOptions {
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    /// Maximum base64 payload size. Default: 4.5MB (below Anthropic's 5MB limit).
    pub max_bytes: Option<u64>,
    pub jpeg_quality: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResizedImage {
    pub data: String,
    pub mime_type: String,
    pub original_width: u32,
    pub original_height: u32,
    pub width: u32,
    pub height: u32,
    pub was_resized: bool,
}

const DEFAULT_MAX_BYTES: u64 = 4_718_592;

struct EncodedCandidate {
    data: String,
    encoded_size: u64,
    mime_type: &'static str,
}

fn encode_candidate(buffer: &[u8], mime_type: &'static str) -> EncodedCandidate {
    let data = STANDARD.encode(buffer);
    EncodedCandidate {
        encoded_size: data.len() as u64,
        data,
        mime_type,
    }
}

fn try_encodings(
    image: &PhotonImage,
    width: u32,
    height: u32,
    jpeg_qualities: &[u8],
) -> Option<Vec<EncodedCandidate>> {
    let resized = image.resize_lanczos3(width, height);
    let mut candidates = vec![encode_candidate(&resized.get_bytes().ok()?, "image/png")];
    for quality in jpeg_qualities {
        candidates.push(encode_candidate(
            &resized.get_bytes_jpeg(*quality).ok()?,
            "image/jpeg",
        ));
    }
    Some(candidates)
}

/// Resize an image to fit within the specified max dimensions and encoded size.
/// Returns `None` if the image cannot be decoded or resized below `max_bytes`.
///
/// Strategy for staying under `max_bytes`:
/// 1. First resize to `max_width`/`max_height`
/// 2. Try both PNG and JPEG formats, pick the smaller one
/// 3. If still too large, try JPEG with decreasing quality
/// 4. If still too large, progressively reduce dimensions until 1x1
pub fn resize_image_in_process(
    input_bytes: &[u8],
    mime_type: &str,
    options: Option<&ImageResizeOptions>,
) -> Option<ResizedImage> {
    let max_width = options.and_then(|o| o.max_width).unwrap_or(2000);
    let max_height = options.and_then(|o| o.max_height).unwrap_or(2000);
    let max_bytes = options
        .and_then(|o| o.max_bytes)
        .unwrap_or(DEFAULT_MAX_BYTES);
    let jpeg_quality = options.and_then(|o| o.jpeg_quality).unwrap_or(80);
    let input_base64_size = (input_bytes.len() as u64).div_ceil(3) * 4;

    let raw = PhotonImage::new_from_byteslice(input_bytes).ok()?;
    let image = apply_exif_orientation(raw, input_bytes);
    let original_width = image.width();
    let original_height = image.height();
    let format = mime_type.split('/').nth(1).unwrap_or("png");

    if original_width <= max_width && original_height <= max_height && input_base64_size < max_bytes
    {
        return Some(ResizedImage {
            data: STANDARD.encode(input_bytes),
            mime_type: if mime_type.is_empty() {
                format!("image/{format}")
            } else {
                mime_type.to_owned()
            },
            original_width,
            original_height,
            width: original_width,
            height: original_height,
            was_resized: false,
        });
    }

    let mut target_width = original_width;
    let mut target_height = original_height;
    if target_width > max_width {
        target_height = (f64::from(target_height) * f64::from(max_width) / f64::from(target_width))
            .round() as u32;
        target_width = max_width;
    }
    if target_height > max_height {
        target_width = (f64::from(target_width) * f64::from(max_height) / f64::from(target_height))
            .round() as u32;
        target_height = max_height;
    }
    let target_width = target_width.max(1);
    let target_height = target_height.max(1);

    let mut quality_steps: Vec<u8> = Vec::new();
    for quality in [jpeg_quality, 85, 70, 55, 40] {
        if !quality_steps.contains(&quality) {
            quality_steps.push(quality);
        }
    }

    let mut current_width = target_width;
    let mut current_height = target_height;
    loop {
        let mut candidates =
            try_encodings(&image, current_width, current_height, &quality_steps)?.into_iter();
        let png = candidates.next()?;
        let jpeg = candidates.next();
        let lower: Vec<EncodedCandidate> = candidates.collect();
        let mut ordered: Vec<EncodedCandidate> = Vec::new();
        match jpeg {
            Some(jpeg) if jpeg.encoded_size < png.encoded_size => {
                ordered.push(jpeg);
                ordered.push(png);
            }
            Some(jpeg) => {
                ordered.push(png);
                ordered.push(jpeg);
            }
            None => ordered.push(png),
        }
        ordered.extend(lower);
        if let Some(candidate) = ordered
            .into_iter()
            .find(|candidate| candidate.encoded_size < max_bytes)
        {
            return Some(ResizedImage {
                data: candidate.data,
                mime_type: candidate.mime_type.to_owned(),
                original_width,
                original_height,
                width: current_width,
                height: current_height,
                was_resized: true,
            });
        }
        if current_width == 1 && current_height == 1 {
            return None;
        }
        let next_width = if current_width == 1 {
            1
        } else {
            ((f64::from(current_width) * 0.75).floor() as u32).max(1)
        };
        let next_height = if current_height == 1 {
            1
        } else {
            ((f64::from(current_height) * 0.75).floor() as u32).max(1)
        };
        if next_width == current_width && next_height == current_height {
            return None;
        }
        current_width = next_width;
        current_height = next_height;
    }
}
