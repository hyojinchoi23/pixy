use serde_json::json;

use crate::types::Content;
use crate::utils::text::content_text;

fn blocks(value: serde_json::Value) -> Content {
    serde_json::from_value(value).expect("content")
}

#[test]
fn passes_string_content_through() {
    assert_eq!(content_text(&Content::Text("hello".into())), "hello");
}

#[test]
fn extracts_text_from_tool_result_content() {
    let content = blocks(json!([
        {"type": "text", "text": "first"},
        {"type": "image", "data": "...", "mimeType": "image/png"},
        {"type": "text", "text": "second"},
    ]));
    assert_eq!(content_text(&content), "first\nsecond");
}
