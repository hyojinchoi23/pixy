//! The Rust port of `packages/schema/src/formats/typebox/idna/label/`.

#![forbid(unsafe_code)]

use pixy_schema::formats::typebox::idna::label::{ascii, puny, unicode};

/// Port of `IsAsciiLabel` (`packages/schema/src/formats/typebox/idna/label/ascii.ts:34`).
pub fn is_ascii_label(value: String) -> Result<bool, String> {
    Ok(ascii::is_ascii_label(&value))
}

/// Port of `IsPunyLabel` (`packages/schema/src/formats/typebox/idna/label/puny.ts:36`).
pub fn is_puny_label(value: String) -> Result<bool, String> {
    Ok(puny::is_puny_label(&value))
}

/// Port of `IsUnicodeLabel` (`packages/schema/src/formats/typebox/idna/label/unicode.ts:63`).
pub fn is_unicode_label(value: String) -> Result<bool, String> {
    Ok(unicode::is_unicode_label(&value))
}
