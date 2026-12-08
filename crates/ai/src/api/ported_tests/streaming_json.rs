use serde_json::{Value, json};

use crate::utils::json_parse::parse_tool_call_arguments;
use crate::utils::streaming_json::{
    Node, StreamingJsonParser, ToolCallArgumentsPreview, ToolCallArgumentsStream,
};

fn pieces(text: &str, size: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(size.max(1))
        .map(|chunk| chunk.iter().collect())
        .collect()
}

fn stream_snapshots(text: &str, size: usize) -> Vec<Option<Value>> {
    let mut parser = StreamingJsonParser::default();
    pieces(text, size)
        .iter()
        .map(|piece| {
            parser.append(piece);
            parser.snapshot_value()
        })
        .collect()
}

fn final_snapshot(text: &str, size: usize) -> Option<Value> {
    stream_snapshots(text, size).pop().flatten()
}

fn whole(text: &str) -> Option<Value> {
    final_snapshot(text, text.chars().count().max(1))
}

fn expect_json(value: &Option<Value>, label: &str) {
    fn walk(value: &Value, label: &str) {
        match value {
            Value::Number(number) => {
                assert!(number.as_f64().is_some_and(f64::is_finite), "{label}")
            }
            Value::Array(items) => items.iter().for_each(|item| walk(item, label)),
            Value::Object(members) => members.values().for_each(|item| walk(item, label)),
            _ => {}
        }
    }
    if let Some(value) = value {
        walk(value, label);
    }
}

fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| same_value(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right.get(key).is_some_and(|other| same_value(value, other))
                })
        }
        _ => left == right,
    }
}

fn same(left: &Option<Value>, right: &Option<Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => same_value(left, right),
        (None, None) => true,
        _ => false,
    }
}

#[test]
fn reads_the_ported_partial_json_and_fix_json_vectors() {
    let vectors: Vec<Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/streaming-json-vectors.json"
    ))
    .expect("vectors");
    assert_eq!(vectors.len(), 74);
    for vector in vectors {
        let input = vector["input"].as_str().expect("input");
        let expected = vector["expected"].get("value").cloned();
        for size in [input.chars().count().max(1), 1, 2] {
            assert!(
                same(&final_snapshot(input, size), &expected),
                "{input:?} size {size}: {:?} vs {expected:?}",
                final_snapshot(input, size)
            );
        }
    }
}

#[test]
fn reads_every_json_test_suite_document_json_parse_accepts_exactly_like_it_and_never_throws_on_the_rest()
 {
    let suite: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/json-test-suite.json"))
            .expect("suite");
    let files = suite["files"].as_object().expect("files");
    assert!(!files.is_empty());
    for (name, encoded) in files {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.as_str().expect("base64"))
            .expect("decode");
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let expected = serde_json::from_str::<Value>(&text).ok();
        for size in [text.chars().count().max(1), 1, 3] {
            let snapshot = final_snapshot(&text, size);
            match &expected {
                Some(expected) => assert_eq!(snapshot.as_ref(), Some(expected), "{name}"),
                None => expect_json(&snapshot, name),
            }
        }
    }
}

const MALFORMED: [&str; 17] = [
    r#"{"a":1 "b":2}"#,
    r#"{"a" 1, "b": 2}"#,
    "{a:1, 'b': 2}",
    r#"{"a":1,,"b":2,}"#,
    "[1 2, , 3,]",
    r#"{"a":[1,2}, "b":3]"#,
    "]]]}}}{",
    r#"{"a":NaN,"b":Infinity,"c":-Infinity,"d":undefined,"e":1}"#,
    r#"{"a":01,"b":1.,"c":.5,"d":+1,"e":0x10,"f":1e}"#,
    r#"{"a":"x"} trailing garbage {"b":2}"#,
    r#"{"a": tru, "b": nulll, "c": falsey}"#,
    r#"{"a":{"b":{"c":"#,
    r#"{"a\": 1}"#,
    r#""unterminated \"#,
    "// comment\n{\"a\":1}",
    "\u{0}{\u{1}\"a\"\u{2}:\u{3}1}",
    r#"{"a":"x"}}}]]]"#,
];

#[test]
fn never_throws_keeps_snapshots_plain_json_and_unchanged_at_every_chunk_size() {
    for text in MALFORMED {
        let reference = whole(text);
        for size in [1, 2, 3, 7] {
            let steps = stream_snapshots(text, size);
            for snapshot in &steps {
                expect_json(snapshot, text);
            }
            assert_eq!(
                steps.last().cloned().flatten(),
                reference,
                "{text} size {size}"
            );
        }
    }
}

#[test]
fn tolerates_missing_commas_and_colons_and_drops_values_in_invalid_positions() {
    assert_eq!(whole(r#"{"a":1 "b":2}"#), Some(json!({"a": 1, "b": 2})));
    assert_eq!(whole(r#"{"a" 1, "b": 2}"#), Some(json!({"a": 1, "b": 2})));
    assert_eq!(whole("[1 2, , 3,]"), Some(json!([1, 2, 3])));
    assert_eq!(
        whole(r#"{"a":NaN,"b":Infinity,"e":1}"#),
        Some(json!({"e": 1}))
    );
    assert_eq!(
        whole(r#"{"a":"x"} trailing garbage {"b":2}"#),
        Some(json!({"a": "x"}))
    );
}

#[test]
fn holds_an_escape_back_until_it_is_complete_at_every_split_position() {
    for (text, value) in [
        (r#"{"a":"x\u00e9y"}"#, "xéy"),
        (r#"{"a":"x\ny"}"#, "x\ny"),
        (r#"{"a":"x\\y"}"#, "x\\y"),
        (r#"{"a":"x\"y"}"#, "x\"y"),
        (r#"{"a":"x\/y"}"#, "x/y"),
    ] {
        let chars: Vec<char> = text.chars().collect();
        for split in 0..=chars.len() {
            let head: String = chars[..split].iter().collect();
            let tail: String = chars[split..].iter().collect();
            let mut parser = StreamingJsonParser::default();
            parser.append(&head);
            if let Some(Value::Object(members)) = parser.snapshot_value()
                && let Some(Value::String(partial)) = members.get("a")
            {
                assert!(
                    value.starts_with(partial.as_str()),
                    "{head:?} -> {partial:?}"
                );
            }
            parser.append(&tail);
            assert_eq!(
                parser.snapshot_value(),
                Some(json!({"a": value})),
                "{text} split {split}"
            );
        }
    }
}

#[test]
fn joins_surrogate_pairs_split_across_pieces_escaped_or_raw() {
    for text in [r#"{"a":"\ud83d\ude00!"}"#, "{\"a\":\"😀!\"}"] {
        let chars: Vec<char> = text.chars().collect();
        for split in 0..=chars.len() {
            let head: String = chars[..split].iter().collect();
            let tail: String = chars[split..].iter().collect();
            let mut parser = StreamingJsonParser::default();
            parser.append(&head);
            let _ = parser.snapshot_value();
            parser.append(&tail);
            assert_eq!(
                parser.snapshot_value(),
                Some(json!({"a": "😀!"})),
                "{text} split {split}"
            );
        }
    }
    let mut parser = StreamingJsonParser::default();
    parser.append(r#"{"a":"\ud83d"#);
    let snapshot = parser.snapshot_value().expect("snapshot");
    assert_eq!(
        snapshot["a"].as_str().map(|text| text.chars().count()),
        Some(1)
    );
}

#[test]
fn keeps_trailing_whitespace_of_an_unterminated_string() {
    let mut parser = StreamingJsonParser::default();
    parser.append("{\"code\":\"x\t\t  ");
    assert_eq!(parser.snapshot_value(), Some(json!({"code": "x\t\t  "})));
}

#[test]
fn keeps_raw_control_characters_and_invalid_escapes_visible_while_streaming() {
    let mut parser = StreamingJsonParser::default();
    parser.append("{\"a\":\"x\ny \\d \\u12\"");
    assert_eq!(
        parser.snapshot_value(),
        Some(json!({"a": "x\ny \\d \\u12"}))
    );
}

#[test]
fn keeps_invalid_u_escapes_literal_without_dropping_fields_10868() {
    assert_eq!(
        final_snapshot(
            r#"{"path":"a.tex","content":"\usepackage{x}","mode":"w"}"#,
            1
        ),
        Some(json!({"path": "a.tex", "content": "\\usepackage{x}", "mode": "w"}))
    );
    assert_eq!(
        final_snapshot(r#"{"text":"caf\u00e9 \url"}"#, 3),
        Some(json!({"text": "café \\url"}))
    );
    let mut parser = StreamingJsonParser::default();
    parser.append(r#"{"text":"ab\u00"#);
    assert_eq!(parser.snapshot_value(), Some(json!({"text": "ab"})));
}

#[test]
fn makes_proto_an_own_member_as_json_parse_does() {
    let text = r#"{"__proto__":{"polluted":true},"b":{"__proto__":"x"}}"#;
    let expected: Value = serde_json::from_str(text).expect("json");
    let chars: Vec<char> = text.chars().collect();
    for split in 0..=chars.len() {
        let head: String = chars[..split].iter().collect();
        let tail: String = chars[split..].iter().collect();
        let mut parser = StreamingJsonParser::default();
        parser.append(&head);
        let _ = parser.snapshot_value();
        parser.append(&tail);
        let value = parser.snapshot_value().expect("snapshot");
        assert_eq!(value, expected, "split {split}");
        assert!(
            value
                .as_object()
                .is_some_and(|members| members.contains_key("__proto__"))
        );
    }
}

#[test]
fn keeps_the_last_value_of_a_duplicate_key_in_the_first_key_s_position_as_json_parse_does() {
    let text = r#"{"a":1,"b":2,"a":"three"}"#;
    let expected: Value = serde_json::from_str(text).expect("json");
    let snapshot = final_snapshot(text, 1).expect("snapshot");
    assert_eq!(snapshot, expected);
    let keys = |value: &Value| {
        value
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&snapshot), keys(&expected));
}

fn depth_of(value: &Node) -> (usize, Value) {
    let mut levels = 0;
    let mut current = value;
    while let Node::Array(items) = current {
        match items.first() {
            Some(inner) => current = inner,
            None => return (levels, Value::Null),
        }
        levels += 1;
    }
    match current {
        Node::Leaf(leaf) => (levels, Value::clone(leaf)),
        _ => (levels, Value::Null),
    }
}

#[test]
fn reads_deep_nesting_without_recursion_and_in_linear_time() {
    let depth = 200_000;
    let text = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let started = cpu_time::ThreadTime::now();
    let mut parser = StreamingJsonParser::default();
    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(7) {
        parser.append(&chunk.iter().collect::<String>());
        parser.snapshot();
    }
    let snapshot = parser.snapshot().expect("snapshot");
    let (levels, value) = depth_of(&snapshot);
    assert_eq!(levels, depth);
    assert_eq!(value, json!(1));
    assert!(started.elapsed().as_secs() < 5);
}

#[test]
fn reads_one_huge_piece_such_as_a_provider_s_complete_arguments_in_linear_time() {
    let content: String = (0..20_000)
        .map(|line| format!("const line{line} = \"value {line}\"; // \\ done\n"))
        .collect();
    let text = json!({"path": "/src/file.ts", "content": &content[..500_000.min(content.len())]})
        .to_string();
    let started = std::time::Instant::now();
    let mut parser = StreamingJsonParser::default();
    parser.append(&text);
    assert_eq!(
        parser.snapshot_value(),
        Some(serde_json::from_str::<Value>(&text).expect("json"))
    );
    assert!(started.elapsed().as_secs() < 5);
}

#[test]
fn keeps_very_large_open_arrays_linear_by_letting_their_preview_lag() {
    let large = json!({"items": (0..100_000).collect::<Vec<_>>()}).to_string();
    let mut preview_parser = ToolCallArgumentsPreview::default();
    let mut preview = json!({});
    let mut shown = 0;
    let chars: Vec<char> = large.chars().collect();
    for chunk in chars.chunks(16) {
        preview_parser.append_to(&chunk.iter().collect::<String>(), &mut preview);
        let items = preview["items"].as_array().map_or(0, Vec::len);
        assert!(items >= shown);
        shown = items;
    }
    let mut parser = StreamingJsonParser::default();
    parser.append(&large);
    assert_eq!(
        parser.snapshot_value(),
        Some(serde_json::from_str::<Value>(&large).expect("json"))
    );
}

#[test]
fn shows_no_arguments_for_deeply_nested_array_and_object_roots_without_overflowing_the_stack() {
    let depth = 200_000;
    let array = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let object = format!("{{\"a\":{}1{}}}", "[".repeat(depth), "]".repeat(depth));
    for text in [array, object] {
        let mut stream = ToolCallArgumentsStream::default();
        let mut stream_preview = json!({});
        let mut preview = ToolCallArgumentsPreview::default();
        let mut shown = json!({});
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(4_000) {
            let piece = chunk.iter().collect::<String>();
            stream.append_to(&piece, &mut stream_preview);
            assert!(stream_preview.is_object());
            preview.append_to(&piece, &mut shown);
            assert!(shown.is_object());
        }
        stream.append_to("", &mut stream_preview);
        assert_eq!(stream_preview, json!({}));
        assert_eq!(shown, json!({}));
    }
}

#[test]
fn converts_snapshots_to_values_only_when_the_snapshot_changed() {
    let items = 5_000;
    let text = json!({"items": (0..items).collect::<Vec<_>>()}).to_string();
    let mut stream = ToolCallArgumentsStream::default();
    let mut converted = 0;
    let chars: Vec<char> = text.chars().collect();
    let appends = chars.chunks(3).count();
    for chunk in chars.chunks(3) {
        if let Some(value) = stream.append_changed(&chunk.iter().collect::<String>()) {
            converted += 1 + value["items"].as_array().map_or(0, Vec::len);
        }
    }
    let credit = appends * (256 + 8 * 3);
    assert!(converted <= 2 * credit, "{converted} > 2 * {credit}");
}

#[test]
fn shows_a_pending_number_up_to_64_characters_and_hides_it_beyond() {
    for (length, shown) in [(64, true), (65, false)] {
        let mut parser = StreamingJsonParser::default();
        parser.append(&format!("[{}", "1".repeat(length)));
        let value = parser.snapshot_value().expect("snapshot");
        assert_eq!(value.as_array().map(Vec::len), Some(usize::from(shown)));
    }
}

#[test]
fn shows_partial_arguments_as_an_object_and_finishes_with_one_full_parse() {
    let mut args = ToolCallArgumentsStream::default();
    let mut preview = Value::Null;
    args.append_to("  ", &mut preview);
    assert_eq!(preview, json!({}));
    args.append_to(r#"{"path":"a.ts","content":"x"#, &mut preview);
    assert_eq!(preview, json!({"path": "a.ts", "content": "x"}));
    args.append_to("y", &mut preview);
    let before = preview.clone();
    args.append_to("", &mut preview);
    assert_eq!(preview, before);
    assert_eq!(
        args.finish(),
        parse_tool_call_arguments(r#"  {"path":"a.ts","content":"xy"#)
    );
    args.append_to(r#""}"#, &mut preview);
    assert_eq!(
        args.finish(),
        (json!({"path": "a.ts", "content": "xy"}), None)
    );
}

#[test]
fn shows_non_object_roots_as_no_arguments_yet() {
    let mut args = ToolCallArgumentsStream::default();
    let mut preview = Value::Null;
    args.append_to("[1,2", &mut preview);
    assert_eq!(preview, json!({}));
    args.append_to("]", &mut preview);
    let (_, error) = args.finish();
    assert!(
        error
            .expect("arguments error")
            .starts_with("Tool arguments must be a JSON object")
    );
}

#[test]
fn replaces_the_text_with_the_provider_s_complete_text_returning_the_missing_piece() {
    let mut args = ToolCallArgumentsStream::default();
    args.append_changed(r#"{"a":"x"#);
    assert_eq!(
        args.replace_changed(r#"{"a":"xyz"}"#),
        (Some(json!({"a": "xyz"})), Some(r#"yz"}"#.to_owned()))
    );
    assert_eq!(
        args.replace_changed(r#"{"b":2}"#),
        (Some(json!({"b": 2})), None)
    );
}
