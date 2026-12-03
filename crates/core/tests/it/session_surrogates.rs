use pixy_core::core::session_manager::parse_session_entries;

#[test]
fn keeps_entries_with_unpaired_surrogate_escapes_like_json_parse() {
    let content = concat!(
        r#"{"type":"session","version":3,"id":"s"}"#,
        "\n",
        r#"{"type":"custom","id":"a","data":"x\ud800y"}"#,
        "\n",
        r#"{"type":"custom","id":"b","data":"😀"}"#,
        "\n",
        r#"{"type":"custom","id":"c","data":"\\ud800"}"#,
        "\n",
    );
    let entries = parse_session_entries(content);
    let data: Vec<&str> = entries
        .iter()
        .skip(1)
        .map(|entry| entry["data"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(data, ["x\u{FFFD}y", "\u{1F600}", "\\ud800"]);
}
