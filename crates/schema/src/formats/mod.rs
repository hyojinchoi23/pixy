pub mod typebox;

use std::sync::Arc;

use crate::types::{FormatCheck, Formats};

pub fn formats() -> Formats {
    use typebox::*;
    type NamedFormat = (&'static str, fn(&str) -> bool);
    let checks: [NamedFormat; 21] = [
        ("date", date::is_date),
        ("date-time", date_time::is_date_time),
        ("duration", duration::is_duration),
        ("email", email::is_email),
        ("hostname", hostname::is_hostname),
        ("idn-email", idn_email::is_idn_email),
        ("idn-hostname", idn_hostname::is_idn_hostname),
        ("ipv4", ipv4::is_ipv4),
        ("ipv6", ipv6::is_ipv6),
        ("iri", iri::is_iri),
        ("iri-reference", iri_reference::is_iri_reference),
        ("json-pointer", json_pointer::is_json_pointer),
        (
            "json-pointer-uri-fragment",
            json_pointer_uri_fragment::is_json_pointer_uri_fragment,
        ),
        ("regex", regex::is_regex),
        (
            "relative-json-pointer",
            relative_json_pointer::is_relative_json_pointer,
        ),
        ("time", |text| time::is_time(text, None)),
        ("uri", uri::is_uri),
        ("uri-reference", uri_reference::is_uri_reference),
        ("uri-template", uri_template::is_uri_template),
        ("url", url::is_url),
        ("uuid", uuid::is_uuid),
    ];
    checks
        .into_iter()
        .map(|(name, check)| {
            let check: FormatCheck = Arc::new(move |value| check(&value.lossy()));
            (name.to_owned(), check)
        })
        .collect()
}
