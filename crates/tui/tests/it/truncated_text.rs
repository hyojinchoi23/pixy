use pixy_tui::components::truncated_text::TruncatedText;
use pixy_tui::tui::Component;
use pixy_tui::utils::visible_width;

fn strip_sgr(line: &str) -> String {
    let mut output = String::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            for next in chars.by_ref() {
                if next == 'm' {
                    break;
                }
            }
        } else {
            output.push(ch);
        }
    }
    output
}

fn red(text: &str) -> String {
    format!("\x1b[31m{text}\x1b[39m")
}

fn blue(text: &str) -> String {
    format!("\x1b[34m{text}\x1b[39m")
}

#[test]
fn pads_output_lines_to_exactly_match_width() {
    let mut text = TruncatedText::new("Hello world", 1, 0);
    let lines = text.render(50);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 50.0);
}

#[test]
fn pads_output_with_vertical_padding_lines_to_width() {
    let mut text = TruncatedText::new("Hello", 0, 2);
    let lines = text.render(40);
    assert_eq!(lines.len(), 5);
    for line in lines.iter() {
        assert_eq!(visible_width(line), 40.0);
    }
}

#[test]
fn truncates_long_text_and_pads_to_width() {
    let long_text =
        "This is a very long piece of text that will definitely exceed the available width";
    let mut text = TruncatedText::new(long_text, 1, 0);
    let lines = text.render(30);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 30.0);
    assert!(strip_sgr(&lines[0]).contains("..."));
}

#[test]
fn preserves_ansi_codes_in_output_and_pads_correctly() {
    let styled_text = format!("{} {}", red("Hello"), blue("world"));
    let mut text = TruncatedText::new(&styled_text, 1, 0);
    let lines = text.render(40);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 40.0);
    assert!(lines[0].contains("\x1b["));
}

#[test]
fn truncates_styled_text_and_adds_reset_code_before_ellipsis() {
    let long_styled_text = red("This is a very long red text that will be truncated");
    let mut text = TruncatedText::new(&long_styled_text, 1, 0);
    let lines = text.render(20);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 20.0);
    assert!(lines[0].contains("\x1b[0m..."));
}

#[test]
fn handles_text_that_fits_exactly() {
    let mut text = TruncatedText::new("Hello world", 1, 0);
    let lines = text.render(30);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 30.0);
    assert!(!strip_sgr(&lines[0]).contains("..."));
}

#[test]
fn handles_empty_text() {
    let mut text = TruncatedText::new("", 1, 0);
    let lines = text.render(30);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 30.0);
}

#[test]
fn stops_at_newline_and_only_shows_first_line() {
    let mut text = TruncatedText::new("First line\nSecond line\nThird line", 1, 0);
    let lines = text.render(40);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 40.0);
    let stripped = strip_sgr(&lines[0]);
    let stripped = stripped.trim();
    assert!(stripped.contains("First line"));
    assert!(!stripped.contains("Second line"));
    assert!(!stripped.contains("Third line"));
}

#[test]
fn truncates_first_line_even_with_newlines_in_text() {
    let mut text = TruncatedText::new(
        "This is a very long first line that needs truncation\nSecond line",
        1,
        0,
    );
    let lines = text.render(25);
    assert_eq!(lines.len(), 1);
    assert_eq!(visible_width(&lines[0]), 25.0);
    let stripped = strip_sgr(&lines[0]);
    assert!(stripped.contains("..."));
    assert!(!stripped.contains("Second line"));
}
