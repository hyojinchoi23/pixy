//! The Rust port of `packages/schema/src/formats/typebox/idna/format/`.

#![forbid(unsafe_code)]

use pixy_schema::formats::typebox::idna::format::{bidi, puny};

/// Port of `HasBidiChars` (`packages/schema/src/formats/typebox/idna/format/bidi.ts:47`).
pub fn has_bidi_chars(value: String) -> Result<bool, String> {
    Ok(bidi::has_bidi_chars(&value))
}

/// Port of `HasRightToLeftCharacters` (`packages/schema/src/formats/typebox/idna/format/bidi.ts:86`).
pub fn has_right_to_left_characters(value: String) -> Result<bool, String> {
    Ok(bidi::has_right_to_left_characters(&value))
}

/// Port of `SatisfiesBidiRule` (`packages/schema/src/formats/typebox/idna/format/bidi.ts:93`).
pub fn satisfies_bidi_rule(value: String) -> Result<bool, String> {
    Ok(bidi::satisfies_bidi_rule(&value))
}

/// Port of `IsAcePrefixed` (`packages/schema/src/formats/typebox/idna/format/puny.ts:51`).
pub fn is_ace_prefixed(value: String) -> Result<bool, String> {
    Ok(puny::is_ace_prefixed(&value))
}

/// Port of `Decode` (`packages/schema/src/formats/typebox/idna/format/puny.ts:70`).
pub fn decode(value: String) -> Result<String, String> {
    puny::decode(&value).map_err(|error| error.to_string())
}

/// Port of `Encode` (`packages/schema/src/formats/typebox/idna/format/puny.ts:128`).
pub fn encode(input: String) -> Result<String, String> {
    Ok(puny::encode(&input))
}
