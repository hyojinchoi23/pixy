use pixy_ai::{
    types::{AssistantContent, Content, InputContent},
    utils::text::{
        assistant_content_text, content_text, content_text_with_separator, input_content_text,
        owned_slice,
    },
};
use serde_json::json;

fn assistant() -> Vec<AssistantContent> {
    serde_json::from_value(json!([
        {"type": "thinking", "thinking": "reasoning"},
        {"type": "text", "text": "first"},
        {"type": "toolCall", "id": "1", "name": "read", "arguments": {}},
        {"type": "text", "text": "second"},
    ]))
    .expect("content")
}

#[test]
fn extracts_assistant_text_blocks() {
    assert_eq!(assistant_content_text(&assistant(), "\n"), "first\nsecond");
}

#[test]
fn supports_custom_separators() {
    assert_eq!(assistant_content_text(&assistant(), ""), "firstsecond");
}

#[test]
fn string_content_passes_through_with_any_separator() {
    assert_eq!(content_text(&Content::Text("hello".into())), "hello");
    assert_eq!(
        content_text_with_separator(&Content::Text("hello".into()), ""),
        "hello"
    );
}

#[test]
fn tool_result_content_honors_the_separator() {
    let blocks: Vec<InputContent> = serde_json::from_value(json!([
        {"type": "text", "text": "first"},
        {"type": "image", "data": "...", "mimeType": "image/png"},
        {"type": "text", "text": "second"},
    ]))
    .expect("blocks");
    assert_eq!(input_content_text(&blocks, ""), "firstsecond");
}

#[test]
fn owned_slice_counts_utf16_units_like_string_slice() {
    assert_eq!(owned_slice("abcdef", 1, Some(3)), "bc");
    assert_eq!(owned_slice("abcdef", 2, None), "cdef");
    assert_eq!(owned_slice("a😀b", 0, Some(3)), "a😀");
    assert_eq!(owned_slice("abc", 5, Some(9)), "");
}
