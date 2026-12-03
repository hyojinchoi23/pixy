use pixy_core::core::tools::truncate::{
    TruncatedBy, TruncationOptions, format_size, slice_head, slice_tail, truncate_head,
    truncate_line, truncate_tail,
};

const EMOJI: &str = "\u{1F600}";

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

#[test]
fn truncate_line_does_not_cut_an_emoji_in_half_at_the_limit() {
    let line = format!("{}{EMOJI}tail", "a".repeat(499));
    let truncated = truncate_line(&line, 500);
    assert!(truncated.was_truncated);
    assert_eq!(
        truncated.text,
        format!("{}... [truncated]", "a".repeat(499))
    );
}

#[test]
fn truncate_line_keeps_an_emoji_that_ends_exactly_at_the_limit() {
    let line = format!("{}{EMOJI}tail", "a".repeat(498));
    assert_eq!(
        truncate_line(&line, 500).text,
        format!("{}{EMOJI}... [truncated]", "a".repeat(498))
    );
}

#[test]
fn slice_head_and_slice_tail_never_split_a_pair() {
    let text = format!("{EMOJI}x{EMOJI}");
    for max in 0..=units(&text) + 1 {
        let head = slice_head(&text, max);
        let tail = slice_tail(&text, max);
        assert!(text.starts_with(&head));
        assert!(text.ends_with(&tail));
        let floor = max.min(units(&text)).saturating_sub(1);
        assert!(units(&head) >= floor);
        assert!(units(&tail) >= floor);
    }
}

#[test]
fn slice_head_and_slice_tail_match_slice_on_text_without_surrogates() {
    assert_eq!(slice_head("abcdef", 3), "abc");
    assert_eq!(slice_tail("abcdef", 3), "def");
    assert_eq!(slice_head("abc", 10), "abc");
    assert_eq!(slice_tail("abc", 10), "abc");
    assert_eq!(slice_head("abc", 0), "");
    assert_eq!(slice_tail("abc", 0), "");
}

#[test]
fn formats_sizes_like_to_fixed() {
    assert_eq!(format_size(512), "512B");
    assert_eq!(format_size(1280), "1.3KB");
    assert_eq!(format_size(50 * 1024), "50.0KB");
    assert_eq!(format_size(1024 * 1024 + 512 * 1024), "1.5MB");
}

#[test]
fn tail_truncation_keeps_the_last_lines_and_counts_a_trailing_newline_once() {
    let content: String = (1..=10).map(|n| format!("{n}\n")).collect();
    let result = truncate_tail(
        &content,
        TruncationOptions {
            max_lines: Some(3),
            max_bytes: None,
        },
    );
    assert!(result.truncated);
    assert_eq!(result.truncated_by, Some(TruncatedBy::Lines));
    assert_eq!(result.content, "8\n9\n10");
    assert_eq!(result.total_lines, 10);
    assert_eq!(result.output_lines, 3);
}

#[test]
fn tail_truncation_keeps_the_end_of_an_over_long_last_line() {
    let content = format!("short\n{}END", "y".repeat(100));
    let result = truncate_tail(
        &content,
        TruncationOptions {
            max_lines: None,
            max_bytes: Some(10),
        },
    );
    assert!(result.last_line_partial);
    assert_eq!(result.content, "yyyyyyyEND");
}

#[test]
fn head_truncation_stops_before_the_line_that_does_not_fit() {
    let content = "aaaa\nbbbb\ncccc\n";
    let result = truncate_head(
        content,
        TruncationOptions {
            max_lines: None,
            max_bytes: Some(9),
        },
    );
    assert_eq!(result.content, "aaaa\nbbbb");
    assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
    let oversized = truncate_head(
        "a long first line\nnext",
        TruncationOptions {
            max_lines: None,
            max_bytes: Some(4),
        },
    );
    assert!(oversized.first_line_exceeds_limit);
    assert_eq!(oversized.content, "");
}

#[test]
fn serializes_the_truncation_result_with_camel_case_keys() {
    let result = truncate_tail(
        "a\nb\nc",
        TruncationOptions {
            max_lines: Some(1),
            max_bytes: None,
        },
    );
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["truncatedBy"], "lines");
    assert_eq!(value["totalLines"], 3);
    assert_eq!(value["lastLinePartial"], false);
}

mod accumulator {
    use pixy_core::{
        core::tools::output_accumulator::{
            OutputAccumulator, OutputAccumulatorOptions, Utf8StreamDecoder, decode_utf8,
        },
        utils::output_files::StdOutputFileSystem,
    };

    #[test]
    fn decodes_characters_split_across_chunks_and_replaces_invalid_bytes() {
        let euro = "€".as_bytes();
        let mut decoder = Utf8StreamDecoder::default();
        assert_eq!(decoder.decode(&euro[..1], true), "");
        assert_eq!(decoder.decode(&euro[1..], true), "€");
        assert_eq!(decoder.decode(&[0xe2, 0x82], true), "");
        assert_eq!(decoder.decode(&[], false), "\u{fffd}");
        assert_eq!(decode_utf8(&[b'a', 0xff, b'b']), "a\u{fffd}b");
    }

    #[test]
    fn strips_a_leading_byte_order_mark_once() {
        assert_eq!(decode_utf8(b"\xef\xbb\xbfhi"), "hi");
        let mut decoder = Utf8StreamDecoder::default();
        assert_eq!(decoder.decode(b"\xef\xbb\xbfa", true), "a");
        assert_eq!(decoder.decode(b"\xef\xbb\xbfb", true), "\u{feff}b");
    }

    #[tokio::test]
    async fn keeps_short_output_in_memory_and_reads_it_back_whole() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut output = OutputAccumulator::new(
            &StdOutputFileSystem,
            dir.path(),
            OutputAccumulatorOptions::default(),
        );
        output.append(b"one\ntwo\n").unwrap();
        output.finish();
        assert!(output.append(b"late").is_err());
        let snapshot = output.snapshot(true);
        assert_eq!(snapshot.content, "one\ntwo\n");
        assert!(!snapshot.truncation.truncated);
        assert_eq!(snapshot.full_output_file, None);
        let full = output.read_full_output(1024).await.unwrap();
        assert_eq!(full.content, "one\ntwo\n");
        assert!(!full.truncated);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
