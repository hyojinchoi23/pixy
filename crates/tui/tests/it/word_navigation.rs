use std::collections::HashMap;

use pixy_tui::word_navigation::{
    Segment, WordNavigationOptions, find_word_backward, find_word_forward,
};

fn backward(text: &str, cursor: usize) -> usize {
    find_word_backward(text, cursor, &WordNavigationOptions::default())
}

fn forward(text: &str, cursor: usize) -> usize {
    find_word_forward(text, cursor, &WordNavigationOptions::default())
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

#[test]
fn backward_basic_words_hello_world() {
    let text = "hello world";
    assert_eq!(backward(text, 11), 6);
    assert_eq!(backward(text, 6), 0);
}

#[test]
fn backward_dotted_foo_bar() {
    let text = "foo.bar";
    assert_eq!(backward(text, 7), 4);
    assert_eq!(backward(text, 4), 3);
    assert_eq!(backward(text, 3), 0);
}

#[test]
fn backward_colon_foo_bar() {
    let text = "foo:bar";
    assert_eq!(backward(text, 7), 4);
    assert_eq!(backward(text, 4), 3);
    assert_eq!(backward(text, 3), 0);
}

#[test]
fn backward_path_path_to_file() {
    let text = "path/to/file";
    assert_eq!(backward(text, 12), 8);
    assert_eq!(backward(text, 8), 7);
    assert_eq!(backward(text, 7), 5);
    assert_eq!(backward(text, 5), 4);
    assert_eq!(backward(text, 4), 0);
}

#[test]
fn backward_cjk_mixed() {
    let text = "你好世界 test";
    assert_eq!(backward(text, units(text)), 5);
    assert_eq!(backward(text, 5), 2);
    assert_eq!(backward(text, 2), 0);
}

#[test]
fn backward_whitespace_at_boundaries() {
    let text = "  hello  ";
    assert_eq!(backward(text, 9), 2);
    assert_eq!(backward(text, 2), 0);
}

#[test]
fn backward_punctuation_run_foo_bar() {
    let text = "foo...bar";
    assert_eq!(backward(text, 9), 6);
    assert_eq!(backward(text, 6), 3);
    assert_eq!(backward(text, 3), 0);
}

#[test]
fn backward_cursor_at_0_returns_0() {
    assert_eq!(backward("hello", 0), 0);
}

#[test]
fn forward_basic_words_hello_world() {
    let text = "hello world";
    assert_eq!(forward(text, 0), 5);
    assert_eq!(forward(text, 5), 11);
}

#[test]
fn forward_dotted_foo_bar() {
    let text = "foo.bar";
    assert_eq!(forward(text, 0), 3);
    assert_eq!(forward(text, 3), 4);
    assert_eq!(forward(text, 4), 7);
}

#[test]
fn forward_colon_foo_bar() {
    let text = "foo:bar";
    assert_eq!(forward(text, 0), 3);
    assert_eq!(forward(text, 3), 4);
    assert_eq!(forward(text, 4), 7);
}

#[test]
fn forward_path_path_to_file() {
    let text = "path/to/file";
    assert_eq!(forward(text, 0), 4);
    assert_eq!(forward(text, 4), 5);
    assert_eq!(forward(text, 5), 7);
    assert_eq!(forward(text, 7), 8);
    assert_eq!(forward(text, 8), 12);
}

#[test]
fn forward_cjk_mixed() {
    let text = "你好世界 test";
    let first_end = forward(text, 0);
    assert!(first_end > 0);
    assert!(first_end <= 4);
    let mut pos = 0;
    while pos < units(text) {
        let next = forward(text, pos);
        if next == pos {
            break;
        }
        pos = next;
    }
    assert_eq!(pos, units(text));
}

#[test]
fn forward_whitespace_at_boundaries() {
    let text = "  hello  ";
    assert_eq!(forward(text, 0), 7);
    assert_eq!(forward(text, 7), 9);
}

#[test]
fn forward_punctuation_run_foo_bar() {
    let text = "foo...bar";
    assert_eq!(forward(text, 0), 3);
    assert_eq!(forward(text, 3), 6);
    assert_eq!(forward(text, 6), 9);
}

#[test]
fn forward_cursor_at_end_returns_end() {
    assert_eq!(forward("hello", 5), 5);
}

const MARKER: &str = "[paste #1 +5 lines]";

fn segment(text: &str, index: usize, is_word_like: bool) -> Segment {
    Segment {
        segment: text.to_string(),
        index,
        is_word_like,
    }
}

fn atomic_text() -> String {
    format!("hello {MARKER} world")
}

fn segment_map() -> HashMap<String, Vec<Segment>> {
    let text = atomic_text();
    let full = vec![
        segment("hello", 0, true),
        segment(" ", 5, false),
        segment(MARKER, 6, true),
        segment(" ", 25, false),
        segment("world", 26, true),
    ];
    HashMap::from([
        (text.clone(), full),
        (
            text.chars().take(26).collect(),
            vec![
                segment("hello", 0, true),
                segment(" ", 5, false),
                segment(MARKER, 6, true),
                segment(" ", 25, false),
            ],
        ),
        (
            text.chars().skip(6).collect(),
            vec![
                segment(MARKER, 0, true),
                segment(" ", 19, false),
                segment("world", 20, true),
            ],
        ),
    ])
}

fn with_atomic_options<T>(run: impl FnOnce(&WordNavigationOptions<'_>) -> T) -> T {
    let map = segment_map();
    let segmenter = move |input: &str| map.get(input).cloned().unwrap_or_default();
    let is_atomic = |segment: &str| segment == MARKER;
    run(&WordNavigationOptions {
        segment: Some(&segmenter),
        is_atomic_segment: Some(&is_atomic),
    })
}

#[test]
fn atomic_backward_skips_word_then_stops_before_atomic_marker() {
    let text = atomic_text();
    let cursor = units(&text);
    assert_eq!(
        with_atomic_options(|options| find_word_backward(&text, cursor, options)),
        26
    );
}

#[test]
fn atomic_backward_skips_whitespace_then_atomic_marker_as_one_unit() {
    let text = atomic_text();
    assert_eq!(
        with_atomic_options(|options| find_word_backward(&text, 26, options)),
        6
    );
}

#[test]
fn atomic_forward_skips_atomic_marker_as_one_unit() {
    let text = atomic_text();
    assert_eq!(
        with_atomic_options(|options| find_word_forward(&text, 6, options)),
        6 + units(MARKER)
    );
}
