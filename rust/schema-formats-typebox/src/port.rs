//! The Rust port of `packages/schema/src/formats/typebox/`.

#![forbid(unsafe_code)]

use pixy_schema::formats::typebox;

/// Port of `IsDate` (`packages/schema/src/formats/typebox/date.ts:40`).
pub fn is_date(value: String) -> Result<bool, String> {
    Ok(typebox::date::is_date(&value))
}

/// Port of `IsDateTime` (`packages/schema/src/formats/typebox/date_time.ts:37`).
pub fn is_date_time(value: String) -> Result<bool, String> {
    Ok(typebox::date_time::is_date_time(&value))
}

/// Port of `IsDuration` (`packages/schema/src/formats/typebox/duration.ts:36`).
pub fn is_duration(value: String) -> Result<bool, String> {
    Ok(typebox::duration::is_duration(&value))
}

/// Port of `IsEmail` (`packages/schema/src/formats/typebox/email.ts:36`).
pub fn is_email(value: String) -> Result<bool, String> {
    Ok(typebox::email::is_email(&value))
}

/// Port of `IsHostname` (`packages/schema/src/formats/typebox/hostname.ts:37`).
pub fn is_hostname(value: String) -> Result<bool, String> {
    Ok(typebox::hostname::is_hostname(&value))
}

/// Port of `IsIdnEmail` (`packages/schema/src/formats/typebox/idn_email.ts:36`).
pub fn is_idn_email(value: String) -> Result<bool, String> {
    Ok(typebox::idn_email::is_idn_email(&value))
}

/// Port of `IsIdnHostname` (`packages/schema/src/formats/typebox/idn_hostname.ts:38`).
pub fn is_idn_hostname(value: String) -> Result<bool, String> {
    Ok(typebox::idn_hostname::is_idn_hostname(&value))
}

/// Port of `IsIPv4` (`packages/schema/src/formats/typebox/ipv4.ts:35`).
pub fn is_i_pv4(value: String) -> Result<bool, String> {
    Ok(typebox::ipv4::is_ipv4(&value))
}

/// Port of `IsIPv6` (`packages/schema/src/formats/typebox/ipv6.ts:36`).
pub fn is_i_pv6(value: String) -> Result<bool, String> {
    Ok(typebox::ipv6::is_ipv6(&value))
}

/// Port of `IsIri` (`packages/schema/src/formats/typebox/iri.ts:56`).
pub fn is_iri(value: String) -> Result<bool, String> {
    Ok(typebox::iri::is_iri(&value))
}

/// Port of `IsIriReference` (`packages/schema/src/formats/typebox/iri_reference.ts:40`).
pub fn is_iri_reference(value: String) -> Result<bool, String> {
    Ok(typebox::iri_reference::is_iri_reference(&value))
}

/// Port of `IsJsonPointer` (`packages/schema/src/formats/typebox/json_pointer.ts:36`).
pub fn is_json_pointer(value: String) -> Result<bool, String> {
    Ok(typebox::json_pointer::is_json_pointer(&value))
}

/// Port of `IsJsonPointerUriFragment` (`packages/schema/src/formats/typebox/json_pointer_uri_fragment.ts:36`).
pub fn is_json_pointer_uri_fragment(value: String) -> Result<bool, String> {
    Ok(typebox::json_pointer_uri_fragment::is_json_pointer_uri_fragment(&value))
}

/// Port of `IsRegex` (`packages/schema/src/formats/typebox/regex.ts:33`).
pub fn is_regex(value: String) -> Result<bool, String> {
    Ok(typebox::regex::is_regex(&value))
}

/// Port of `IsRelativeJsonPointer` (`packages/schema/src/formats/typebox/relative_json_pointer.ts:36`).
pub fn is_relative_json_pointer(value: String) -> Result<bool, String> {
    Ok(typebox::relative_json_pointer::is_relative_json_pointer(
        &value,
    ))
}

/// Port of `IsTime` (`packages/schema/src/formats/typebox/time.ts:35`).
pub fn is_time(value: String, strict_time_zone: Option<bool>) -> Result<bool, String> {
    Ok(typebox::time::is_time(&value, strict_time_zone))
}

/// Port of `IsUri` (`packages/schema/src/formats/typebox/uri.ts:36`).
pub fn is_uri(value: String) -> Result<bool, String> {
    Ok(typebox::uri::is_uri(&value))
}

/// Port of `IsUriReference` (`packages/schema/src/formats/typebox/uri_reference.ts:36`).
pub fn is_uri_reference(value: String) -> Result<bool, String> {
    Ok(typebox::uri_reference::is_uri_reference(&value))
}

/// Port of `IsUriTemplate` (`packages/schema/src/formats/typebox/uri_template.ts:38`).
pub fn is_uri_template(value: String) -> Result<bool, String> {
    Ok(typebox::uri_template::is_uri_template(&value))
}

/// Port of `IsUrl` (`packages/schema/src/formats/typebox/url.ts:34`).
pub fn is_url(value: String) -> Result<bool, String> {
    Ok(typebox::url::is_url(&value))
}

/// Port of `IsUuid` (`packages/schema/src/formats/typebox/uuid.ts:36`).
pub fn is_uuid(value: String) -> Result<bool, String> {
    Ok(typebox::uuid::is_uuid(&value))
}
