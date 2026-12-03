use pixy_tui::utils::{GraphemeCellRange, get_grapheme_cell_range, slice_with_width};

fn slice(line: &str, start: f64, length: f64) -> (String, f64) {
    let slice = slice_with_width(line, start, length, true);
    (slice.text, slice.width)
}

#[test]
fn slices_box_drawing_arrows_and_cjk_by_cell() {
    let line = "│ a → 中文 ✓ │";
    assert_eq!(slice(line, 0.0, 6.0), ("│ a → ".to_string(), 6.0));
    assert_eq!(slice(line, 6.0, 4.0), ("中文".to_string(), 4.0));
    assert_eq!(slice(line, 7.0, 3.0), ("文".to_string(), 2.0));
    assert_eq!(
        get_grapheme_cell_range(line, 7.0),
        Some(GraphemeCellRange {
            start: 6.0,
            end: 8.0
        })
    );
}

#[test]
fn keeps_clusters_that_join_standalone_characters() {
    let family = "x👨\u{200d}❤y";
    assert_eq!(slice(family, 1.0, 2.0).0, "👨\u{200d}❤");
    let accented = "→e\u{0301}→";
    assert_eq!(slice(accented, 1.0, 1.0), ("e\u{0301}".to_string(), 1.0));
    assert_eq!(
        get_grapheme_cell_range(accented, 2.0),
        Some(GraphemeCellRange {
            start: 2.0,
            end: 3.0
        })
    );
}
