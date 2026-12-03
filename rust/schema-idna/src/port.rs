//! The Rust port of `packages/schema/src/formats/typebox/idna/`.

#![forbid(unsafe_code)]

use pixy_schema::formats::typebox::idna::{hostname, idn_hostname};

/// Port of `IsHostname` (`packages/schema/src/formats/typebox/idna/hostname.ts:38`).
pub fn is_hostname(value: String) -> Result<bool, String> {
    Ok(hostname::is_hostname(&value))
}

/// Port of `IsIdnHostname` (`packages/schema/src/formats/typebox/idna/idn-hostname.ts:65`).
pub fn is_idn_hostname(value: String) -> Result<bool, String> {
    Ok(idn_hostname::is_idn_hostname(&value))
}
