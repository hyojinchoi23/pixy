use pixy_tui::alt_screen_search::{
    AltScreenSearchIndex, AltScreenSearchSegment, find_alt_screen_search_matches,
    get_alt_screen_search_match_key,
};

fn segment(row: usize, start_col: i64, end_col: i64) -> AltScreenSearchSegment {
    AltScreenSearchSegment {
        row,
        start_col,
        end_col,
    }
}

fn lines(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn searches_normalized_rendered_transcript_text_across_rows() {
    let matches =
        find_alt_screen_search_matches(&lines(&["alpha QUICK", "brown fox"]), "quick brown");
    assert_eq!(matches.len(), 1);
    assert_eq!(
        matches[0].segments,
        vec![segment(0, 6, 11), segment(1, 0, 5)]
    );
    assert_eq!(get_alt_screen_search_match_key(&matches[0]), "0:6:1:5");
}

#[test]
fn maps_normalized_ascii_and_unicode_search_matches_back_to_rendered_columns() {
    let matches = find_alt_screen_search_matches(
        &lines(&["\x1b[31mfoo  bar\x1b[0m", "A界🙂éZ"]),
        "oo   bar\nA界🙂é",
    );
    assert_eq!(matches.len(), 1);
    assert_eq!(
        matches[0].segments,
        vec![segment(0, 1, 3), segment(0, 5, 8), segment(1, 0, 6)]
    );
}

#[test]
fn reuses_indexed_transcript_matches_until_the_query_or_rendered_lines_change() {
    let mut index = AltScreenSearchIndex::new();
    let source = lines(&["alpha needle", "omega"]);
    let initial = index.search(&source, "needle");
    assert!(initial.changed);
    assert_eq!(initial.matches.len(), 1);

    let cached = index.search(&source, "needle");
    assert!(!cached.changed);
    assert_eq!(cached.matches.len(), 1);

    let changed_query = index.search(&source, "omega");
    assert!(changed_query.changed);
    assert_eq!(changed_query.matches[0].segments, vec![segment(1, 0, 5)]);

    let changed_lines = index.search(&lines(&["alpha needle", "no match"]), "omega");
    assert!(changed_lines.changed);
    assert!(changed_lines.matches.is_empty());
}
