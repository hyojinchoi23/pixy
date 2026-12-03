use pixy_schema::formats::typebox::{
    email::is_email, idn_email::is_idn_email, iri::is_iri, iri_reference::is_iri_reference,
    regex::is_regex, uri_reference::is_uri_reference, url::is_url,
};

#[test]
fn distinguishes_legacy_and_unicode_ignore_case() {
    assert!(is_email("user@EXAMPLE.ORG"));
    assert!(!is_email("user@K"));
    assert!(!is_uri_reference("ſ://example.org"));
    assert!(is_idn_email("😀@𐐀.org"));
    assert!(is_idn_email("user@e\u{0301}.org"));
}

#[test]
fn counts_utf16_code_units_before_narrowing_ipv_future() {
    let iri = format!("http://[v1.a]/{}", "😀".repeat(1016));
    assert!(is_iri(&iri));
    assert!(!is_iri(&format!("{iri}😀")));
}

#[test]
fn accepts_node_url_authorities() {
    assert!(is_iri_reference("///example.org/path"));
    assert!(!is_iri_reference("///"));
    assert!(is_url("https://xn--/"));
    assert!(is_url("https://%78%6e--pokxncvks/"));
    assert!(!is_url("https://xn--.é/"));
    assert!(!is_url("https://xn--%2f/"));
    assert!(!is_url("https://xn--.1/"));
    assert!(!is_url("https://xn--:65536/"));
}

#[test]
fn validates_saturated_ecmascript_repetition_bounds() {
    assert!(is_regex("a{4294967296,4294967295}"));
    assert!(!is_regex("a{4294967296,3}"));
    assert!(!is_regex("a{3,2}"));
    assert!(!is_regex("a{4294967296,4294967295}["));
}
