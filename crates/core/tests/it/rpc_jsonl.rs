use pixy_core::modes::rpc::jsonl::{JsonlEvent, JsonlLineReader, JsonlLines, serialize_json_line};
use serde_json::{Value, json};

async fn read_all(chunks: &[&[u8]]) -> (Vec<String>, Option<String>) {
    let (mut writer, reader) = tokio::io::duplex(1 << 16);
    let owned: Vec<Vec<u8>> = chunks.iter().map(|chunk| chunk.to_vec()).collect();
    let feeder = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        for chunk in owned {
            writer.write_all(&chunk).await.unwrap();
        }
    });
    let mut lines = JsonlLines::new(reader);
    let mut seen = Vec::new();
    loop {
        match lines.next_event().await {
            JsonlEvent::Line(line) => seen.push(line),
            JsonlEvent::End(last) => {
                feeder.await.unwrap();
                return (seen, last);
            }
        }
    }
}

#[test]
fn serializes_strict_jsonl_records_without_escaping_unicode_separators() {
    let line = serialize_json_line(&json!({"text": "a\u{2028}b\u{2029}c"})).unwrap();

    assert!(line.contains("a\u{2028}b\u{2029}c"));
    assert!(line.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(line.trim()).unwrap(),
        json!({"text": "a\u{2028}b\u{2029}c"})
    );
}

#[tokio::test]
async fn splits_on_lf_only_and_preserves_u2028_u2029_inside_payloads() {
    let record = serialize_json_line(&json!({"text": "a\u{2028}b\u{2029}c"})).unwrap();

    let (lines, last) = read_all(&[record.as_bytes()]).await;

    assert_eq!(lines.len(), 1);
    assert_eq!(last, None);
    assert_eq!(
        serde_json::from_str::<Value>(&lines[0]).unwrap(),
        json!({"text": "a\u{2028}b\u{2029}c"})
    );
}

#[test]
fn does_not_join_a_line_whose_handler_threw_with_the_next_line() {
    let mut reader = JsonlLineReader::new();
    let mut handled = Vec::new();
    let mut failures = 0;

    for chunk in [&b"pre"[..], b"fix\n", b"next\n"] {
        for line in reader.push(chunk) {
            if line == "prefix" {
                failures += 1;
                continue;
            }
            handled.push(line);
        }
    }

    assert_eq!(failures, 1);
    assert_eq!(handled, ["next"]);
}

#[tokio::test]
async fn handles_crlf_delimited_input() {
    let (lines, last) = read_all(&[b"{\"a\":1}\r\n{\"b\":2}\r\n"]).await;

    assert_eq!(lines, ["{\"a\":1}", "{\"b\":2}"]);
    assert_eq!(last, None);
}

#[tokio::test]
async fn emits_a_final_line_without_trailing_lf() {
    let (lines, last) = read_all(&[b"{\"a\":1}"]).await;

    assert!(lines.is_empty());
    assert_eq!(last.as_deref(), Some("{\"a\":1}"));
}

#[test]
fn keeps_a_multibyte_character_split_across_chunks() {
    let bytes = "{\"text\":\"가나\"}\n".as_bytes();
    let split = bytes.iter().position(|byte| *byte >= 0x80).unwrap() + 1;
    let mut reader = JsonlLineReader::new();

    assert!(reader.push(&bytes[..split]).is_empty());
    assert_eq!(reader.push(&bytes[split..]), ["{\"text\":\"가나\"}"]);
}

#[test]
fn replaces_invalid_bytes_and_a_truncated_final_character() {
    let mut reader = JsonlLineReader::new();

    assert_eq!(reader.push(b"a\xffb\n"), ["a\u{fffd}b"]);
    assert!(reader.push(b"tail\xe2\x82").is_empty());
    assert_eq!(reader.finish().as_deref(), Some("tail\u{fffd}"));
}
