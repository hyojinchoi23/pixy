use base64::{Engine, engine::general_purpose::STANDARD};

use super::{exif_orientation::apply_exif_orientation, photon::PhotonImage};

/// Decode base64 like Node's `Buffer.from(text, "base64")`: padding and stray characters are tolerated.
pub fn decode_base64_lenient(text: &str) -> Vec<u8> {
    use base64::{
        alphabet,
        engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
    };
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '=' => break,
            '-' => cleaned.push('+'),
            '_' => cleaned.push('/'),
            ch if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/') => cleaned.push(ch),
            _ => {}
        }
    }
    if cleaned.len() % 4 == 1 {
        cleaned.pop();
    }
    let engine = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    engine.decode(cleaned).unwrap_or_default()
}

fn encode_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let raw = PhotonImage::new_from_byteslice(bytes).ok()?;
    apply_exif_orientation(raw, bytes).get_bytes().ok()
}

pub fn convert_image_bytes_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    encode_png(bytes)
}

/// Convert an image to PNG for terminal display. The Kitty graphics protocol requires PNG (`f=100`).
pub fn convert_to_png(base64_data: &str, mime_type: &str) -> Option<(String, String)> {
    if mime_type == "image/png" {
        return Some((base64_data.to_owned(), mime_type.to_owned()));
    }
    let png = convert_image_bytes_to_png(&decode_base64_lenient(base64_data))?;
    Some((STANDARD.encode(png), "image/png".to_owned()))
}

/// A synchronous base64-to-base64 PNG transcoder, as pi-tui's Kitty image rendering expects.
pub fn load_png_transcoder() -> impl Fn(&str) -> Option<String> {
    |base64_data| {
        let png = encode_png(&decode_base64_lenient(base64_data))?;
        Some(STANDARD.encode(png))
    }
}
