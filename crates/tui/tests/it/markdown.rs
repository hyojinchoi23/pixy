use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pixy_tui::components::markdown::{
    DefaultTextStyle, Markdown, MarkdownOptions, MarkdownTheme, StyleFn,
};
use pixy_tui::terminal_image::{ImageProtocol, TerminalCapabilities, TerminalImages};
use pixy_tui::tui::{Component, RenderedLines, TuiEnv, rendered};

use crate::chalk::{self, default_markdown_theme, style};
use crate::virtual_terminal::{FakeHost, Harness};

struct Fixture {
    env: TuiEnv,
    images: Rc<RefCell<TerminalImages>>,
}

fn fixture() -> Fixture {
    let images = Rc::new(RefCell::new(TerminalImages::new()));
    Fixture {
        env: TuiEnv {
            host: Rc::new(FakeHost::new()),
            images: images.clone(),
        },
        images,
    }
}

fn set_capabilities(
    f: &Fixture,
    images: Option<ImageProtocol>,
    true_color: bool,
    hyperlinks: bool,
) {
    f.images
        .borrow_mut()
        .set_capabilities(TerminalCapabilities {
            images,
            true_color,
            hyperlinks,
        });
}

fn markdown_with(
    f: &Fixture,
    text: &str,
    padding_x: usize,
    theme: MarkdownTheme,
    default_style: Option<DefaultTextStyle>,
    options: Option<MarkdownOptions>,
) -> Markdown {
    Markdown::new(
        f.env.clone(),
        text,
        padding_x,
        0,
        theme,
        default_style,
        options,
    )
}

fn markdown(f: &Fixture, text: &str) -> Markdown {
    markdown_with(f, text, 0, default_markdown_theme(), None, None)
}

fn render_lines(text: &str, width: i64) -> Vec<String> {
    let f = fixture();
    markdown(&f, text).render(width).to_vec()
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\x1b' && chars.get(index + 1) == Some(&'[') {
            let mut end = index + 2;
            while end < chars.len() && (chars[end].is_ascii_digit() || chars[end] == ';') {
                end += 1;
            }
            if chars.get(end) == Some(&'m') {
                index = end + 1;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn strip_osc8(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(start) = rest.find("\x1b]8;;") {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 5..];
        match tail.find("\x1b\\") {
            Some(end) => rest = &tail[end + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

fn plain(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| strip_ansi(line).trim_end().to_owned())
        .collect()
}

fn plain_render(text: &str, width: i64) -> Vec<String> {
    plain(&render_lines(text, width))
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn joined_plain(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| strip_ansi(line))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CellStyle {
    fg: Option<u32>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
}

fn cell_styles(line: &str) -> Vec<(char, CellStyle)> {
    let chars: Vec<char> = line.chars().collect();
    let mut cells = Vec::new();
    let mut state = CellStyle::default();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\x1b' && chars.get(index + 1) == Some(&'[') {
            let mut end = index + 2;
            while end < chars.len() && !('@'..='~').contains(&chars[end]) {
                end += 1;
            }
            if chars.get(end) == Some(&'m') {
                let body: String = chars[index + 2..end].iter().collect();
                let params: Vec<u32> = if body.is_empty() {
                    vec![0]
                } else {
                    body.split(';')
                        .map(|part| part.parse().unwrap_or(0))
                        .collect()
                };
                let mut at = 0;
                while at < params.len() {
                    match params[at] {
                        0 => state = CellStyle::default(),
                        1 => state.bold = true,
                        2 => state.dim = true,
                        3 => state.italic = true,
                        4 => state.underline = true,
                        22 => {
                            state.bold = false;
                            state.dim = false;
                        }
                        23 => state.italic = false,
                        24 => state.underline = false,
                        code @ (30..=37 | 90..=97) => state.fg = Some(0x100_0000 | code),
                        38 => {
                            if params.get(at + 1) == Some(&2) && at + 4 < params.len() {
                                state.fg = Some(
                                    (params[at + 2] << 16) | (params[at + 3] << 8) | params[at + 4],
                                );
                                at += 4;
                            } else if params.get(at + 1) == Some(&5) {
                                state.fg =
                                    Some(0x200_0000 | params.get(at + 2).copied().unwrap_or(0));
                                at += 2;
                            }
                        }
                        39 => state.fg = None,
                        _ => {}
                    }
                    at += 1;
                }
            }
            index = end + 1;
            continue;
        }
        if chars[index] == '\x1b' && chars.get(index + 1) == Some(&']') {
            let mut end = index + 2;
            while end + 1 < chars.len() && !(chars[end] == '\x1b' && chars[end + 1] == '\\') {
                end += 1;
            }
            index = end + 2;
            continue;
        }
        cells.push((chars[index], state));
        index += 1;
    }
    cells
}

fn cell_text(cells: &[(char, CellStyle)]) -> String {
    cells.iter().map(|(ch, _)| *ch).collect()
}

fn cell_index(cells: &[(char, CellStyle)], needle: &str, from: usize) -> Option<usize> {
    let text: Vec<char> = cell_text(cells).chars().collect();
    let pattern: Vec<char> = needle.chars().collect();
    (from..text.len().saturating_sub(pattern.len() - 1))
        .find(|at| text[*at..*at + pattern.len()] == pattern[..])
}

fn cell_last_index(cells: &[(char, CellStyle)], needle: char) -> Option<usize> {
    cells.iter().rposition(|(ch, _)| *ch == needle)
}

fn row_containing(rows: &[Vec<(char, CellStyle)>], needles: &[&str]) -> Option<usize> {
    rows.iter().position(|cells| {
        let text = cell_text(cells);
        needles.iter().all(|needle| text.contains(needle))
    })
}

fn styled_rows(lines: &[String]) -> Vec<Vec<(char, CellStyle)>> {
    lines.iter().map(|line| cell_styles(line)).collect()
}

fn gray() -> StyleFn {
    style(&[chalk::GRAY])
}

fn gray_italic() -> DefaultTextStyle {
    DefaultTextStyle {
        color: Some(gray()),
        italic: true,
        ..Default::default()
    }
}

fn color_style(color: chalk::Chain) -> DefaultTextStyle {
    DefaultTextStyle {
        color: Some(style(color)),
        ..Default::default()
    }
}

#[test]
fn caches_transformed_markdown_by_source_and_available_width() {
    let f = fixture();
    let calls: Rc<RefCell<Vec<(String, usize)>>> = Rc::new(RefCell::new(Vec::new()));
    let recorded = calls.clone();
    let mut md = markdown_with(
        &f,
        "source",
        2,
        default_markdown_theme(),
        None,
        Some(MarkdownOptions {
            transform: Some(Rc::new(move |source, available_width| {
                recorded
                    .borrow_mut()
                    .push((source.to_owned(), available_width));
                format!("{source} {available_width}")
            })),
            ..Default::default()
        }),
    );
    let trimmed = |lines: RenderedLines| -> Vec<String> {
        lines
            .iter()
            .map(|line| strip_ansi(line).trim().to_owned())
            .collect()
    };

    assert_eq!(trimmed(md.render(80)), strs(&["source 76"]));
    md.render(80);
    assert_eq!(trimmed(md.render(60)), strs(&["source 56"]));
    assert_eq!(
        *calls.borrow(),
        vec![("source".to_owned(), 76), ("source".to_owned(), 56)]
    );

    md.set_text("updated");
    assert_eq!(trimmed(md.render(60)), strs(&["updated 56"]));
    assert_eq!(calls.borrow().last(), Some(&("updated".to_owned(), 56)));

    md.invalidate();
    md.render(60);
    assert_eq!(calls.borrow().last(), Some(&("updated".to_owned(), 56)));
    assert_eq!(calls.borrow().len(), 4);
}

fn counting_theme(calls: Rc<RefCell<Vec<String>>>) -> MarkdownTheme {
    MarkdownTheme {
        highlight_code: Some(Rc::new(move |code, lang| {
            calls
                .borrow_mut()
                .push(format!("{}:{code}", lang.unwrap_or("")));
            code.split('\n')
                .map(|line| chalk::apply(&[chalk::GREEN], line))
                .collect()
        })),
        ..default_markdown_theme()
    }
}

#[test]
fn highlights_a_code_block_once_across_streamed_text_and_resizes_and_again_after_invalidate() {
    let f = fixture();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let mut md = markdown_with(
        &f,
        "```ts\nx\n```",
        0,
        counting_theme(calls.clone()),
        None,
        None,
    );
    md.render(80);
    md.set_text("```ts\nx\n```\n\nafter");
    md.render(40);
    assert_eq!(*calls.borrow(), strs(&["ts:x"]));
    md.invalidate();
    md.render(40);
    assert_eq!(*calls.borrow(), strs(&["ts:x", "ts:x"]));
}

#[test]
fn renders_a_block_again_when_the_block_after_it_changes_its_spacing() {
    let f = fixture();
    let mut md = markdown(&f, "# Title");
    md.render(80);
    md.set_text("# Title\nfoo");
    let lines: Vec<String> = md
        .render(80)
        .iter()
        .map(|line| strip_ansi(line).trim().to_owned())
        .collect();
    assert_eq!(lines, strs(&["Title", "", "foo"]));
}

#[test]
fn follows_changed_reference_link_definitions() {
    let f = fixture();
    set_capabilities(&f, None, false, false);
    let mut md = markdown(&f, "[a][x]\n\n[x]: https://one.example");
    md.render(80);
    md.set_text("[a][x]\n\n[x]: https://two.example");
    let lines = md.render(80);
    assert!(strip_ansi(&lines.join("\n")).contains("https://two.example"));
}

#[test]
fn keeps_hard_breaks_after_an_inline_image_as_separate_rows() {
    let f = fixture();
    set_capabilities(&f, Some(ImageProtocol::Kitty), false, false);
    let image = "\x1b_Ga=T,f=100,q=2,c=20,r=3,C=1;AAAA\x1b\\";
    let mut md = markdown(&f, &format!("`{image}`  \n` `  \n` `\n\n- one"));
    let lines = md.render(80);
    assert!(lines.iter().all(|line| !line.contains('\n')));
    assert!(lines[0].contains(image));
    let rest: Vec<String> = lines[1..]
        .iter()
        .map(|line| strip_ansi(line).trim().to_owned())
        .collect();
    assert_eq!(rest, strs(&["", "", "", "- one"]));
}

fn plain_untrimmed(lines: &[String]) -> Vec<String> {
    lines.iter().map(|line| strip_ansi(line)).collect()
}

#[test]
fn should_render_simple_nested_list() {
    let lines = render_lines("- Item 1\n  - Nested 1.1\n  - Nested 1.2\n- Item 2", 80);
    assert!(!lines.is_empty());
    let plain_lines = plain_untrimmed(&lines);
    assert!(plain_lines.iter().any(|line| line.contains("- Item 1")));
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("    - Nested 1.1"))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("    - Nested 1.2"))
    );
    assert!(plain_lines.iter().any(|line| line.contains("- Item 2")));
}

#[test]
fn should_render_deeply_nested_list() {
    let lines = render_lines("- Level 1\n  - Level 2\n    - Level 3\n      - Level 4", 80);
    let plain_lines = plain_untrimmed(&lines);
    assert!(plain_lines.iter().any(|line| line.contains("- Level 1")));
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("    - Level 2"))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("        - Level 3"))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("            - Level 4"))
    );
}

#[test]
fn should_render_ordered_nested_list() {
    let lines = render_lines(
        "1. First\n   1. Nested first\n   2. Nested second\n2. Second",
        80,
    );
    let plain_lines = plain_untrimmed(&lines);
    assert!(plain_lines.iter().any(|line| line.contains("1. First")));
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("    1. Nested first"))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("    2. Nested second"))
    );
    assert!(plain_lines.iter().any(|line| line.contains("2. Second")));
}

#[test]
fn should_normalize_ordered_list_markers_by_default() {
    assert_eq!(
        plain_render("1. alpha\n1. beta\n1. gamma", 80),
        strs(&["1. alpha", "2. beta", "3. gamma"])
    );
}

#[test]
fn should_preserve_source_list_markers_when_configured() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        "  4. forth\n  3. third\n\n10) ten\n7) seven\n\n+ plus\n* star\n- minus\n+",
        0,
        default_markdown_theme(),
        None,
        Some(MarkdownOptions {
            preserve_ordered_list_markers: true,
            ..Default::default()
        }),
    );
    assert_eq!(
        plain(&md.render(80)),
        strs(&[
            "4. forth", "3. third", "", "10) ten", "7) seven", "", "+ plus", "* star", "- minus",
            "+",
        ])
    );
}

#[test]
fn should_render_mixed_ordered_and_unordered_nested_lists() {
    let lines = render_lines(
        "1. Ordered item\n   - Unordered nested\n   - Another nested\n2. Second ordered\n   - More nested",
        80,
    );
    let plain_lines = plain_untrimmed(&lines);
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("1. Ordered item"))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("    - Unordered nested"))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("2. Second ordered"))
    );
}

#[test]
fn should_render_blank_lines_between_loose_list_items() {
    let source = "1. Lorem ipsum dolor sit amet.\n\n   Ut enim ad minim veniam.\n\n2. Duis aute irure dolor.\n\n   Excepteur sint occaecat cupidatat.\n\n3. Beep boop";
    assert_eq!(
        plain_render(source, 80),
        strs(&[
            "1. Lorem ipsum dolor sit amet.",
            "",
            "   Ut enim ad minim veniam.",
            "",
            "2. Duis aute irure dolor.",
            "",
            "   Excepteur sint occaecat cupidatat.",
            "",
            "3. Beep boop",
        ])
    );
}

#[test]
fn should_render_task_list_markers() {
    assert_eq!(
        plain_render("- [ ] beep\n- [x] boop", 80),
        strs(&["- [ ] beep", "- [x] boop"])
    );
}

#[test]
fn should_maintain_numbering_when_code_blocks_are_not_indented_llm_output() {
    let source = "1. First item\n\n```typescript\n// code block\n```\n\n2. Second item\n\n```typescript\n// another code block\n```\n\n3. Third item";
    let lines = render_lines(source, 80);
    let numbered: Vec<String> = lines
        .iter()
        .map(|line| strip_ansi(line).trim().to_owned())
        .filter(|line| {
            let digits = line.chars().take_while(char::is_ascii_digit).count();
            digits > 0 && line[digits..].starts_with('.')
        })
        .collect();
    assert_eq!(numbered.len(), 3, "{numbered:?}");
    assert!(numbered[0].starts_with("1."));
    assert!(numbered[1].starts_with("2."));
    assert!(numbered[2].starts_with("3."));
}

#[test]
fn should_indent_wrapped_unordered_list_lines() {
    assert_eq!(
        plain_render("- alpha beta gamma delta epsilon", 20),
        strs(&["- alpha beta gamma", "  delta epsilon"])
    );
}

#[test]
fn should_indent_wrapped_ordered_list_lines() {
    assert_eq!(
        plain_render("1. alpha beta gamma delta epsilon", 20),
        strs(&["1. alpha beta gamma", "   delta epsilon"])
    );
}

#[test]
fn should_indent_wrapped_ordered_list_lines_with_multi_digit_markers() {
    assert_eq!(
        plain_render("10. alpha beta gamma delta epsilon", 21),
        strs(&["10. alpha beta gamma", "    delta epsilon"])
    );
}

#[test]
fn should_indent_wrapped_nested_list_lines() {
    assert_eq!(
        plain_render("- parent\n  - alpha beta gamma delta epsilon", 24),
        strs(&["- parent", "    - alpha beta gamma", "      delta epsilon"])
    );
}

#[test]
fn should_indent_wrapped_nested_list_lines_under_ordered_parents() {
    assert_eq!(
        plain_render("1. parent\n   - alpha beta gamma delta epsilon", 24),
        strs(&["1. parent", "    - alpha beta gamma", "      delta epsilon"])
    );
}

#[test]
fn should_render_and_wrap_blockquotes_inside_list_items() {
    assert_eq!(
        plain_render("- > alpha beta gamma delta epsilon zeta", 24),
        strs(&["- │ alpha beta gamma", "  │ delta epsilon zeta"])
    );
}

fn quote_theme() -> MarkdownTheme {
    MarkdownTheme {
        quote: Rc::new(|text: &str| format!("\x1b[38;2;18;52;86m{text}\x1b[39m")),
        ..default_markdown_theme()
    }
}

#[test]
fn should_keep_the_quote_color_after_list_bullets_inside_blockquotes() {
    let quote_color = 0x12_34_56;
    let theme = MarkdownTheme {
        list_bullet: Rc::new(|text: &str| format!("\x1b[38;2;129;162;190m{text}\x1b[39m")),
        ..quote_theme()
    };
    let f = fixture();
    set_capabilities(&f, None, true, false);
    let mut md = markdown_with(
        &f,
        "> - alpha beta gamma delta epsilon\n> 1. one two",
        0,
        theme,
        None,
        None,
    );
    let rows = styled_rows(&md.render(30));
    for word in ["alpha", "delta", "one"] {
        let row = row_containing(&rows, &[word]).unwrap_or_else(|| panic!("Missing {word}"));
        let col = cell_index(&rows[row], word, 0).unwrap();
        assert_eq!(
            rows[row][col].1.fg,
            Some(quote_color),
            "Wrong color for {word}"
        );
    }
}

#[test]
fn should_render_and_wrap_code_blocks_inside_list_items() {
    assert_eq!(
        plain_render("- ```ts\n  alpha beta gamma delta epsilon zeta\n  ```", 24),
        strs(&[
            "- ```ts",
            "    alpha beta gamma",
            "  delta epsilon zeta",
            "  ```"
        ])
    );
}

const SIMPLE_TABLE: &str = "| Name | Age |\n| --- | --- |\n| Alice | 30 |\n| Bob | 25 |";

#[test]
fn should_render_simple_table() {
    let plain_lines = plain_untrimmed(&render_lines(SIMPLE_TABLE, 80));
    for word in ["Name", "Age", "Alice", "Bob", "│", "─"] {
        assert!(plain_lines.iter().any(|line| line.contains(word)), "{word}");
    }
}

#[test]
fn should_render_row_dividers_between_data_rows() {
    let plain_lines = plain_untrimmed(&render_lines(SIMPLE_TABLE, 80));
    assert_eq!(
        plain_lines.iter().filter(|line| line.contains('┼')).count(),
        2
    );
}

#[test]
fn should_keep_column_width_at_least_the_longest_word() {
    let longest_word = "superlongword";
    let source = format!(
        "| Column One | Column Two |\n| --- | --- |\n| {longest_word} short | otherword |\n| small | tiny |"
    );
    let plain_lines = plain_untrimmed(&render_lines(&source, 32));
    let data_line = plain_lines
        .iter()
        .find(|line| line.contains(longest_word))
        .expect("Expected data row containing longest word");
    let segments: Vec<&str> = data_line.split('│').collect();
    let first_segment = segments[1];
    let first_column_width = first_segment.chars().count() - 2;
    assert!(
        first_column_width >= longest_word.len(),
        "{first_column_width}"
    );
}

#[test]
fn should_render_table_with_alignment() {
    let source = "| Left | Center | Right |\n| :--- | :---: | ---: |\n| A | B | C |\n| Long text | Middle | End |";
    let plain_lines = plain_untrimmed(&render_lines(source, 80));
    for word in ["Left", "Center", "Right", "Long text"] {
        assert!(plain_lines.iter().any(|line| line.contains(word)), "{word}");
    }
}

#[test]
fn should_handle_tables_with_varying_column_widths() {
    let source = "| Short | Very long column header |\n| --- | --- |\n| A | This is a much longer cell content |\n| B | Short |";
    let lines = render_lines(source, 80);
    assert!(!lines.is_empty());
    let plain_lines = plain_untrimmed(&lines);
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("Very long column header"))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains("This is a much longer cell content"))
    );
}

fn char_len(line: &str) -> usize {
    line.chars().count()
}

#[test]
fn should_wrap_table_cells_when_table_exceeds_available_width() {
    let source = "| Command | Description | Example |\n| --- | --- | --- |\n| npm install | Install all dependencies | npm install |\n| npm run build | Build the project | npm run build |";
    let plain_lines = plain_render(source, 50);
    for line in &plain_lines {
        assert!(char_len(line) <= 50, "{line}");
    }
    let all_text = plain_lines.join(" ");
    for word in ["Command", "Description", "npm install", "Install"] {
        assert!(all_text.contains(word), "{word}");
    }
}

#[test]
fn should_not_leak_wrapped_link_styles_into_table_borders_or_plain_cells() {
    let source = "| Link | Plain |\n| --- | --- |\n| [**one two three four five six**](https://example.com) | normal text |";
    for hyperlinks in [true, false] {
        let f = fixture();
        set_capabilities(&f, None, false, hyperlinks);
        let mut md = markdown(&f, source);
        let rows = styled_rows(&md.render(24));
        let row = row_containing(&rows, &["one", "norm"]).expect("Missing wrapped table row");
        let cells = &rows[row];
        let link_col = cell_index(cells, "one", 0).unwrap();
        let separator_col = cell_index(cells, "│", link_col).unwrap();
        let plain_col = cell_index(cells, "norm", 0).unwrap();
        assert!(separator_col > link_col && plain_col > separator_col);
        assert!(cells[link_col].1.fg.is_some());
        assert!(cells[separator_col].1.fg.is_none());
        assert!(cells[plain_col].1.fg.is_none());
        assert!(cells[link_col].1.bold);
        assert!(!cells[separator_col].1.bold);
        assert!(!cells[plain_col].1.bold);

        if !hyperlinks {
            let url_row = row_containing(&rows, &["https"]).expect("Missing fallback URL row");
            let url_cells = &rows[url_row];
            let url_col = cell_index(url_cells, "https", 0).unwrap();
            let url_separator_col = cell_index(url_cells, "│", url_col).unwrap();
            let url_border_col = cell_last_index(url_cells, '│').unwrap();
            assert!(url_separator_col > url_col && url_border_col > url_separator_col);
            assert!(url_cells[url_col].1.dim);
            assert!(!url_cells[url_separator_col].1.dim);
            assert!(!url_cells[url_border_col].1.dim);
        }
    }
}

#[test]
fn should_restore_the_enclosing_style_after_a_wrapped_table_link() {
    let quote_color = 0x12_34_56;
    let theme = MarkdownTheme {
        link: Rc::new(|text: &str| format!("\x1b[38;2;129;162;190m{text}\x1b[39m")),
        ..quote_theme()
    };
    let source = "> | Link | Plain |\n> | --- | --- |\n> | [one two three four five six](https://example.com) | normal text |";
    let f = fixture();
    set_capabilities(&f, None, true, true);
    let mut md = markdown_with(&f, source, 0, theme, None, None);
    let rows = styled_rows(&md.render(28));
    let row =
        row_containing(&rows, &["one", "normal"]).expect("Missing wrapped blockquote table row");
    let cells = &rows[row];
    let link_col = cell_index(cells, "one", 0).unwrap();
    let separator_col = cell_index(cells, "│", link_col).unwrap();
    let plain_col = cell_index(cells, "normal", 0).unwrap();
    assert!(separator_col > link_col && plain_col > separator_col);
    assert_ne!(cells[link_col].1.fg, Some(quote_color));
    assert_eq!(cells[separator_col].1.fg, Some(quote_color));
    assert_eq!(cells[plain_col].1.fg, Some(quote_color));

    let final_row = row_containing(&rows, &["five six"]).expect("Missing final wrapped link row");
    let final_cells = &rows[final_row];
    let final_link_col = cell_index(final_cells, "five six", 0).unwrap();
    let final_separator_col = cell_index(final_cells, "│", final_link_col).unwrap();
    let final_border_col = cell_last_index(final_cells, '│').unwrap();
    assert!(final_border_col > final_separator_col);
    assert_eq!(final_cells[final_separator_col].1.fg, Some(quote_color));
    assert_eq!(final_cells[final_border_col].1.fg, Some(quote_color));
}

#[test]
fn should_wrap_long_cell_content_to_multiple_lines() {
    let source = "| Header |\n| --- |\n| This is a very long cell content that should wrap |";
    let plain_lines = plain_render(source, 25);
    let data_rows = plain_lines
        .iter()
        .filter(|line| line.starts_with('│') && !line.contains('─'))
        .count();
    assert!(data_rows > 2, "{data_rows}");
    let all_text = plain_lines.join(" ");
    for phrase in ["very long", "cell content", "should wrap"] {
        assert!(all_text.contains(phrase), "{phrase}");
    }
}

#[test]
fn should_wrap_long_unbroken_tokens_inside_table_cells_not_only_at_line_start() {
    let f = fixture();
    set_capabilities(&f, None, false, false);
    let url = "https://example.com/this/is/a/very/long/url/that/should/wrap";
    let mut md = markdown(&f, &format!("| Value |\n| --- |\n| prefix {url} |"));
    let width = 30;
    let plain_lines = plain(&md.render(width));
    for line in &plain_lines {
        assert!(char_len(line) <= width as usize, "{line}");
    }
    let table_lines: Vec<&String> = plain_lines
        .iter()
        .filter(|line| line.starts_with('│'))
        .collect();
    assert!(!table_lines.is_empty());
    for line in &table_lines {
        assert_eq!(line.matches('│').count(), 2, "{line}");
    }
    let extracted: String = plain_lines
        .join("")
        .chars()
        .filter(|ch| !"│├┤─".contains(*ch) && !ch.is_whitespace())
        .collect();
    assert!(extracted.contains("prefix"));
    assert!(extracted.contains(url));
}

#[test]
fn should_wrap_styled_inline_code_inside_table_cells_without_breaking_borders() {
    let width = 20;
    let lines = render_lines(
        "| Code |\n| --- |\n| `averyveryveryverylongidentifier` |",
        width,
    );
    assert!(lines.join("\n").contains("\x1b[33m"));
    let plain_lines = plain(&lines);
    for line in &plain_lines {
        assert!(char_len(line) <= width as usize, "{line}");
    }
    for line in plain_lines.iter().filter(|line| line.starts_with('│')) {
        assert_eq!(line.matches('│').count(), 2, "{line}");
    }
}

#[test]
fn should_handle_extremely_narrow_width_gracefully() {
    let lines = render_lines("| A | B | C |\n| --- | --- | --- |\n| 1 | 2 | 3 |", 15);
    assert!(!lines.is_empty());
    for line in plain(&lines) {
        assert!(char_len(&line) <= 15, "{line}");
    }
}

#[test]
fn should_render_table_correctly_when_it_fits_naturally() {
    let plain_lines = plain_render("| A | B |\n| --- | --- |\n| 1 | 2 |", 80);
    let header = plain_lines
        .iter()
        .find(|line| line.contains('A') && line.contains('B'))
        .expect("Should have header row");
    assert!(header.contains('│'));
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains('├') && line.contains('┼'))
    );
    assert!(
        plain_lines
            .iter()
            .any(|line| line.contains('1') && line.contains('2'))
    );
}

#[test]
fn should_respect_paddingx_when_calculating_table_width() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        "| Column One | Column Two |\n| --- | --- |\n| Data 1 | Data 2 |",
        2,
        default_markdown_theme(),
        None,
        None,
    );
    let plain_lines = plain(&md.render(40));
    for line in &plain_lines {
        assert!(char_len(line) <= 40, "{line}");
    }
    let table_row = plain_lines.iter().find(|line| line.contains('│')).unwrap();
    assert!(table_row.starts_with("  "));
}

#[test]
fn should_not_add_a_trailing_blank_line_when_table_is_the_last_rendered_block() {
    let plain_lines = plain_render("| Name |\n| --- |\n| Alice |", 80);
    assert_ne!(plain_lines.last().map(String::as_str), Some(""));
}

#[test]
fn should_render_lists_and_tables_together() {
    let source = "# Test Document\n\n- Item 1\n  - Nested item\n- Item 2\n\n| Col1 | Col2 |\n| --- | --- |\n| A | B |";
    let plain_lines = plain_untrimmed(&render_lines(source, 80));
    for needle in [
        "Test Document",
        "- Item 1",
        "    - Nested item",
        "Col1",
        "│",
    ] {
        assert!(
            plain_lines.iter().any(|line| line.contains(needle)),
            "{needle}"
        );
    }
}

#[test]
fn renders_inline_dollar_and_parenthesis_delimiters() {
    let source = r"A map $\mathbb{C}^3 \to \mathbb{C}^3$, $xy$, $x-y$, $-x$, $\frac{1}{2}$, $\rightarrow$, and \(s \to \infty\).";
    assert_eq!(
        plain_render(source, 80),
        strs(&["A map ℂ³ → ℂ³, xy, x-y, -x, 1/2, →, and s → ∞."])
    );
}

#[test]
fn renders_display_dollar_delimiters_without_markdown_escape_corruption() {
    let source = "Before\n\n$$\\{3x+2y,\\; x \\in \\{0, \\pm 1\\}\\}$$\n\nafter";
    assert_eq!(
        plain_render(source, 80),
        strs(&["Before", "", "{3x+2y, x ∈ {0, ± 1}}", "", "after"])
    );
}

#[test]
fn renders_display_bracket_delimiters() {
    let source =
        "Before\n\n\\[\nE \\approx \\frac{0.1\\ \\text{lux}}{100\\ \\text{lm/W}}\n\\]\n\nafter";
    assert_eq!(
        plain_render(source, 80),
        strs(&[
            "Before",
            "",
            "    0.1 lux",
            "E ≈ ────────",
            "    100 lm/W",
            "",
            "after"
        ])
    );
}

#[test]
fn aligns_matrix_rows_with_the_opening_delimiter() {
    let source = "Consider the matrix\n\n\\[\nA=\n\\begin{pmatrix}\n\\pi & 0\\\\\n0 & \\frac{1}{\\pi}\n\\end{pmatrix}.\n\\]";
    assert_eq!(
        plain_render(source, 80),
        strs(&[
            "Consider the matrix",
            "",
            "A = ⎛ π │ 0   ⎞",
            "    ⎝ 0 │ 1/π ⎠."
        ])
    );
}

#[test]
fn renders_lower_limits_beneath_display_operators() {
    let source = "\\[\n\\lim_{x\\to 0}\\frac{\\frac{\\sin x}{x}-1}{\\frac{e^x-1}{x}-1}=0\n\\]";
    assert_eq!(
        plain_render(source, 80),
        strs(&[
            "     (sin x)/x-1",
            "lim  ─────────── = 0",
            "x→0  (eˣ-1)/x-1"
        ])
    );
}

#[test]
fn renders_math_inside_lists_and_tables() {
    let source = "- Formula: $F_1 = u^2$\n\n| Value |\n| --- |\n| $\\mathbb{C}^3$ |";
    let output = plain_render(source, 80).join("\n");
    assert!(output.contains("- Formula: F₁ = u²"));
    assert!(output.contains("│ ℂ³"));
}

#[test]
fn does_not_treat_currency_shell_variables_or_code_spans_as_math() {
    let source = "Costs $5 and $10 or $8k–$12k; use `$x$`, $HOME, and ${PATH}.";
    assert_eq!(
        plain_render(source, 80),
        strs(&["Costs $5 and $10 or $8k–$12k; use $x$, $HOME, and ${PATH}."])
    );
    let shell_variables = "Paths: $HOME/$USER and $XDG_CONFIG_HOME/$APP_CONFIG";
    assert_eq!(plain_render(shell_variables, 80), strs(&[shell_variables]));
}

#[test]
fn keeps_markdown_after_an_unclosed_currency_dollar_sign() {
    let cases: [(&str, &[&str]); 3] = [
        (
            "Costs +$50 for **this** option.",
            &["Costs +$50 for this option."],
        ),
        (
            "**A:** costs +$50 (once).\n**B:** next.",
            &["A: costs +$50 (once).", "B: next."],
        ),
        (
            "**A:** costs $x + y\n**B:** next.",
            &["A: costs $x + y", "B: next."],
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(plain_render(source, 80), strs(expected));
    }
}

#[test]
fn preserves_unsupported_and_incomplete_latex_exactly() {
    for source in [
        r"Unknown $x + \unknown{y}$ after",
        r"Streaming $\mathbb{C}^3",
    ] {
        assert_eq!(plain_render(source, 80), strs(&[source]));
    }
}

#[test]
fn preserves_incomplete_backslash_delimiters_while_streaming() {
    assert_eq!(
        plain_render(r"Map \(\mathbb{C}^3", 80),
        strs(&[r"Map \(\mathbb{C}^3"])
    );
    assert_eq!(plain_render("\\[\nx^2", 80), strs(&["\\[", "x^2"]));
}

#[test]
fn does_not_render_latex_inside_escaped_delimiters_or_code_fences() {
    let source = [
        "Escaped \\$x-y\\$.",
        "",
        "```text",
        "$\\mathbb{C}^3$",
        "```",
    ]
    .join("\n");
    assert_eq!(
        plain_render(&source, 80),
        strs(&["Escaped $x-y$.", "", "```text", "  $\\mathbb{C}^3$", "```"])
    );
}

#[test]
fn allows_latex_rendering_to_be_disabled() {
    let f = fixture();
    let source =
        "$$\n\\widetilde Y_{sf}\n=\n(1-w_{sf})\\mu_{sf}^{\\mathrm{MAR}}\n$$\n\nInline \\(A_{sf}\\)";
    let mut md = markdown_with(
        &f,
        source,
        0,
        default_markdown_theme(),
        None,
        Some(MarkdownOptions {
            render_latex: false,
            ..Default::default()
        }),
    );
    assert_eq!(
        plain(&md.render(80)),
        strs(&[
            "$$",
            "\\widetilde Y_{sf}",
            "=",
            "(1-w_{sf})\\mu_{sf}^{\\mathrm{MAR}}",
            "$$",
            "",
            "Inline \\(A_{sf}\\)",
        ])
    );
}

#[test]
fn falls_back_to_raw_source_when_display_math_is_wider_than_the_content_width() {
    let source = [
        "\\[",
        "\\frac{\\partial^2 u}{\\partial x^2} + \\frac{\\partial^2 u}{\\partial y^2} = \\sum_{i=1}^{n} \\frac{1}{i^2} + \\int_0^1 f(x)\\,dx",
        "\\]",
    ]
    .join("\n");
    assert_eq!(
        plain_render(&source, 40),
        strs(&[
            "∂² u   ∂² u   n   1   1",
            "──── + ──── = ∑   ── +∫ f(x) dx",
            "∂ x²   ∂ y²  i=1  i²  0",
        ])
    );
    let narrow = plain_render(&source, 30);
    assert_eq!(narrow[0], "\\[");
    assert_eq!(narrow[narrow.len() - 1], "\\]");
    assert!(!narrow.iter().any(|line| line.contains('─')));
    assert!(narrow.iter().all(|line| char_len(line) <= 30));
}

const TABLE: [&str; 3] = ["| A | B |", "|---|---|", "| 1 | 2 |"];
const RENDERED_TABLE: [&str; 5] = [
    "┌───┬───┐",
    "│ A │ B │",
    "├───┼───┤",
    "│ 1 │ 2 │",
    "└───┴───┘",
];

fn join_lines(parts: &[&[&str]]) -> Vec<String> {
    parts
        .iter()
        .flat_map(|part| part.iter().map(|line| (*line).to_owned()))
        .collect()
}

fn source_lines(parts: &[&[&str]]) -> String {
    join_lines(parts).join("\n")
}

#[test]
fn renders_a_table_after_an_orphan_dollar_dollar_opener() {
    let source = source_lines(&[&["Intro", "", "$$", ""], &TABLE, &["", "After"]]);
    assert_eq!(
        plain_render(&source, 80),
        join_lines(&[&["Intro", "", "$$", ""], &RENDERED_TABLE, &["", "After"]])
    );
}

#[test]
fn renders_a_table_after_an_orphan_dollar_dollar_opener_with_math_like_content() {
    let source = source_lines(&[&["$$", "x = 1", ""], &TABLE]);
    assert_eq!(
        plain_render(&source, 80),
        join_lines(&[&["$$", "x = 1", ""], &RENDERED_TABLE])
    );
}

#[test]
fn does_not_pair_an_unclosed_dollar_dollar_with_a_later_dollar_dollar_across_a_table() {
    let source = source_lines(&[
        &["Intro", "", "$$", "x = 1", ""],
        &TABLE,
        &["", "$$", "y^2", "$$"],
    ]);
    assert_eq!(
        plain_render(&source, 80),
        join_lines(&[
            &["Intro", "", "$$", "x = 1", ""],
            &RENDERED_TABLE,
            &["", "y²"]
        ])
    );
}

#[test]
fn renders_a_single_column_table_with_a_pipe_free_aligned_delimiter_after_an_orphan_dollar_dollar()
{
    let source = ["$$", "", "| A |", ":---:", "| 1 |"].join("\n");
    assert_eq!(
        plain_render(&source, 80),
        strs(&["$$", "", "┌───┐", "│ A │", "├───┤", "│ 1 │", "└───┘"])
    );
}

#[test]
fn renders_a_table_after_an_orphan_bracket_opener() {
    let source = source_lines(&[&[r"\\[", "x^2", ""], &TABLE]);
    assert_eq!(
        plain_render(&source, 80),
        join_lines(&[&["", r"\[", "x^2", ""], &RENDERED_TABLE])
    );
}

#[test]
fn does_not_pair_an_unclosed_bracket_with_a_later_bracket_across_a_table() {
    let source = source_lines(&[&[r"\\[", "x = 1", ""], &TABLE, &["", r"\\[", "y^2", r"\\]"]]);
    assert_eq!(
        plain_render(&source, 80),
        join_lines(&[
            &["", r"\[", "x = 1", ""],
            &RENDERED_TABLE,
            &["", r"\", "", r"\[", "y^2", r"\\]"],
        ])
    );
}

#[test]
fn renders_a_table_with_a_pipe_free_header_after_an_orphan_dollar_dollar() {
    let source = ["$$", "x^2", "", "Value", "| --- |", "1"].join("\n");
    assert_eq!(
        plain_render(&source, 80),
        strs(&[
            "$$",
            "x^2",
            "",
            "┌───────┐",
            "│ Value │",
            "├───────┤",
            "│ 1     │",
            "└───────┘",
        ])
    );
}

#[test]
fn still_renders_closed_multi_line_display_math_followed_by_a_table() {
    let source = source_lines(&[&["$$", "a", "+ b", "$$", ""], &TABLE]);
    assert_eq!(
        plain_render(&source, 80),
        join_lines(&[&["a + b", ""], &RENDERED_TABLE])
    );
}

#[test]
fn switches_from_raw_to_rendered_math_when_a_streamed_delimiter_closes() {
    let f = fixture();
    let mut md = markdown(&f, r"Map $\mathbb{C}^3");
    assert_eq!(plain(&md.render(80)), strs(&[r"Map $\mathbb{C}^3"]));
    md.set_text(r"Map $\mathbb{C}^3$");
    assert_eq!(plain(&md.render(80)), strs(&["Map ℂ³"]));
}

#[test]
fn should_normalize_escaped_punctuation_by_default() {
    assert_eq!(plain_render(r#""\""#, 80), strs(&[r#""""#]));
}

#[test]
fn should_preserve_source_backslash_escapes_when_configured() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        r#""\""#,
        0,
        default_markdown_theme(),
        None,
        Some(MarkdownOptions {
            preserve_backslash_escapes: true,
            ..Default::default()
        }),
    );
    assert_eq!(plain(&md.render(80)), strs(&[r#""\""#]));
}

#[test]
fn should_preserve_gray_italic_styling_after_inline_code() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        "This is thinking with `inline code` and more text after",
        1,
        default_markdown_theme(),
        Some(gray_italic()),
        None,
    );
    let joined = md.render(80).join("\n");
    assert!(joined.contains("inline code"));
    assert!(joined.contains("\x1b[90m"));
    assert!(joined.contains("\x1b[3m"));
    assert!(joined.contains("\x1b[33m"));
}

#[test]
fn should_preserve_gray_italic_styling_after_bold_text() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        "This is thinking with **bold text** and more after",
        1,
        default_markdown_theme(),
        Some(gray_italic()),
        None,
    );
    let joined = md.render(80).join("\n");
    assert!(joined.contains("bold text"));
    assert!(joined.contains("\x1b[90m"));
    assert!(joined.contains("\x1b[3m"));
    assert!(joined.contains("\x1b[1m"));
}

struct MarkdownWithInput {
    markdown: Markdown,
    markdown_line_count: Rc<Cell<usize>>,
}

impl Component for MarkdownWithInput {
    fn render(&mut self, width: i64) -> RenderedLines {
        let lines = self.markdown.render(width);
        self.markdown_line_count.set(lines.len());
        let mut all = lines.to_vec();
        all.push("INPUT".to_owned());
        rendered(all)
    }

    fn invalidate(&mut self) {
        self.markdown.invalidate();
    }
}

#[test]
fn should_not_leak_styles_into_following_lines_when_rendered_in_tui() {
    let mut h = Harness::new(80.0, 6.0);
    let env = TuiEnv {
        host: h.host.clone(),
        images: h.images.clone(),
    };
    let count = Rc::new(Cell::new(0));
    let component = MarkdownWithInput {
        markdown: Markdown::new(
            env,
            "This is thinking with `inline code`",
            1,
            0,
            default_markdown_theme(),
            Some(gray_italic()),
            None,
        ),
        markdown_line_count: count.clone(),
    };
    h.tui.add_child(Rc::new(RefCell::new(component)));
    h.tui.start();
    h.wait_for_render();

    assert!(count.get() > 0);
    assert!(!h.terminal.borrow().is_italic(count.get(), 0));
    h.tui.stop();
}

#[test]
fn should_have_only_one_blank_line_between_code_block_and_following_paragraph() {
    let source = "hello world\n\n```js\nconst hello = \"world\";\n```\n\nagain, hello world";
    let plain_lines = plain_render(source, 80);
    let closing = plain_lines
        .iter()
        .position(|line| line == "```")
        .expect("closing backticks");
    let after = &plain_lines[closing + 1..];
    assert_eq!(
        after.iter().position(|line| !line.is_empty()),
        Some(1),
        "{after:?}"
    );
}

#[test]
fn should_normalize_paragraph_and_code_block_spacing_to_one_blank_line() {
    let cases = [
        "hello this is text\n```\ncode block\n```\nmore text",
        "hello this is text\n\n```\ncode block\n```\n\nmore text",
    ];
    let expected = strs(&[
        "hello this is text",
        "",
        "```",
        "  code block",
        "```",
        "",
        "more text",
    ]);
    for text in cases {
        assert_eq!(plain_render(text, 80), expected, "{text:?}");
    }
}

#[test]
fn should_not_add_a_trailing_blank_line_when_code_block_is_the_last_rendered_block() {
    for text in [
        "```js\nconst hello = 'world';\n```",
        "hello world\n\n```js\nconst hello = 'world';\n```",
    ] {
        assert_ne!(plain_render(text, 80).last().map(String::as_str), Some(""));
    }
}

#[test]
fn should_have_only_one_blank_line_between_divider_and_following_paragraph() {
    let plain_lines = plain_render("hello world\n\n---\n\nagain, hello world", 80);
    let divider = plain_lines
        .iter()
        .position(|line| line.contains('─'))
        .expect("divider");
    let after = &plain_lines[divider + 1..];
    assert_eq!(
        after.iter().position(|line| !line.is_empty()),
        Some(1),
        "{after:?}"
    );
}

#[test]
fn should_not_add_a_trailing_blank_line_when_divider_is_the_last_rendered_block() {
    assert_ne!(plain_render("---", 80).last().map(String::as_str), Some(""));
}

#[test]
fn should_have_only_one_blank_line_between_heading_and_following_paragraph() {
    let plain_lines = plain_render("# Hello\n\nThis is a paragraph", 80);
    let heading = plain_lines
        .iter()
        .position(|line| line.contains("Hello"))
        .expect("heading");
    let after = &plain_lines[heading + 1..];
    assert_eq!(
        after.iter().position(|line| !line.is_empty()),
        Some(1),
        "{after:?}"
    );
}

#[test]
fn should_not_add_a_trailing_blank_line_when_heading_is_the_last_rendered_block() {
    assert_ne!(
        plain_render("# Hello", 80).last().map(String::as_str),
        Some("")
    );
}

#[test]
fn should_have_only_one_blank_line_between_blockquote_and_following_paragraph() {
    let plain_lines = plain_render("hello world\n\n> This is a quote\n\nagain, hello world", 80);
    let quote = plain_lines
        .iter()
        .position(|line| line.contains("This is a quote"))
        .expect("quote");
    let after = &plain_lines[quote + 1..];
    assert_eq!(
        after.iter().position(|line| !line.is_empty()),
        Some(1),
        "{after:?}"
    );
}

#[test]
fn should_not_add_a_trailing_blank_line_when_blockquote_is_the_last_rendered_block() {
    assert_ne!(
        plain_render("> This is a quote", 80)
            .last()
            .map(String::as_str),
        Some("")
    );
}

#[test]
fn should_render_quotes_nested_deeper_than_the_width_allows_without_exploding() {
    let f = fixture();
    let source = format!("{}x", ">".repeat(60));
    let mut md = markdown_with(&f, &source, 1, default_markdown_theme(), None, None);
    let plain_lines = plain(&md.render(80));
    assert_eq!(plain_lines.len(), 1, "{plain_lines:?}");
    assert!(plain_lines[0].ends_with('x'), "{plain_lines:?}");
}

#[test]
fn should_apply_consistent_styling_to_all_lines_in_lazy_continuation_blockquote() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        ">Foo\nbar",
        0,
        default_markdown_theme(),
        Some(color_style(&[chalk::MAGENTA])),
        None,
    );
    let lines = md.render(80);
    let quoted = plain_untrimmed(&lines)
        .iter()
        .filter(|line| line.starts_with("│ "))
        .count();
    assert_eq!(quoted, 2, "{lines:?}");
    let foo_line = lines
        .iter()
        .find(|line| line.contains("Foo"))
        .expect("Foo line");
    let bar_line = lines
        .iter()
        .find(|line| line.contains("bar"))
        .expect("bar line");
    assert!(foo_line.contains("\x1b[3m"));
    assert!(bar_line.contains("\x1b[3m"));
    assert!(!foo_line.contains("\x1b[35m"));
    assert!(!bar_line.contains("\x1b[35m"));
}

#[test]
fn should_not_apply_the_default_message_color_to_html_and_latex_blocks_inside_blockquotes() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        "> <div>html</div>\n\n> $$\n> latex\n> $$",
        0,
        default_markdown_theme(),
        Some(color_style(&[chalk::MAGENTA])),
        Some(MarkdownOptions {
            render_latex: false,
            ..Default::default()
        }),
    );
    let lines = md.render(80);
    for word in ["html", "latex"] {
        let line = lines
            .iter()
            .find(|candidate| candidate.contains(word))
            .expect(word);
        assert!(line.contains("\x1b[3m"), "{word}: {line}");
        assert!(!line.contains("\x1b[35m"), "{word}: {line}");
    }
}

#[test]
fn should_apply_consistent_styling_to_explicit_multiline_blockquote() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        ">Foo\n>bar",
        0,
        default_markdown_theme(),
        Some(color_style(&[("36", "39")])),
        None,
    );
    let lines = md.render(80);
    let quoted = plain_untrimmed(&lines)
        .iter()
        .filter(|line| line.starts_with("│ "))
        .count();
    assert_eq!(quoted, 2);
    let foo_line = lines.iter().find(|line| line.contains("Foo")).unwrap();
    let bar_line = lines.iter().find(|line| line.contains("bar")).unwrap();
    assert!(foo_line.contains("\x1b[3m"));
    assert!(bar_line.contains("\x1b[3m"));
    assert!(!foo_line.contains("\x1b[36m"));
    assert!(!bar_line.contains("\x1b[36m"));
}

#[test]
fn should_render_list_content_inside_blockquotes() {
    let lines = render_lines("> 1. bla bla\n> - nested bullet", 80);
    let quoted: Vec<String> = plain_untrimmed(&lines)
        .into_iter()
        .filter(|line| line.starts_with("│ "))
        .collect();
    assert!(
        quoted.iter().any(|line| line.contains("1. bla bla")),
        "{quoted:?}"
    );
    assert!(
        quoted.iter().any(|line| line.contains("- nested bullet")),
        "{quoted:?}"
    );
}

#[test]
fn should_wrap_long_blockquote_lines_and_add_border_to_each_wrapped_line() {
    let long_text =
        "This is a very long blockquote line that should wrap to multiple lines when rendered";
    let plain_lines = plain_render(&format!("> {long_text}"), 30);
    let content: Vec<&String> = plain_lines.iter().filter(|line| !line.is_empty()).collect();
    assert!(content.len() > 1, "{content:?}");
    for line in &content {
        assert!(line.starts_with("│ "), "{line}");
    }
    let all_text = content
        .iter()
        .map(|line| line.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    for phrase in ["very long", "blockquote", "multiple"] {
        assert!(all_text.contains(phrase), "{phrase}");
    }
}

#[test]
fn should_properly_indent_wrapped_blockquote_lines_with_styling() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        "> This is styled text that is long enough to wrap",
        0,
        default_markdown_theme(),
        Some(DefaultTextStyle {
            color: Some(style(&[chalk::YELLOW])),
            italic: true,
            ..Default::default()
        }),
        None,
    );
    let lines = md.render(25);
    for line in plain(&lines).iter().filter(|line| !line.is_empty()) {
        assert!(line.starts_with("│ "), "{line}");
    }
    let output = lines.join("\n");
    assert!(output.contains("\x1b[3m"));
    assert!(!output.contains("\x1b[33m"));
}

#[test]
fn should_render_inline_formatting_inside_blockquotes_and_reapply_quote_styling_after() {
    let lines = render_lines("> Quote with **bold** and `code`", 80);
    let plain_lines = plain_untrimmed(&lines);
    assert!(plain_lines.iter().any(|line| line.starts_with("│ ")));
    let all_plain = plain_lines.join(" ");
    for word in ["Quote with", "bold", "code"] {
        assert!(all_plain.contains(word), "{word}");
    }
    let output = lines.join("\n");
    assert!(output.contains("\x1b[1m"));
    assert!(output.contains("\x1b[33m"));
    assert!(output.contains("\x1b[3m"));
}

fn preceding_chunk(joined: &str, needle: &str) -> String {
    let index = joined.find(needle).expect("text after styled span");
    assert!(index > 0);
    let start = joined[..index]
        .char_indices()
        .rev()
        .nth(39)
        .map_or(0, |(position, _)| position);
    joined[start..index].to_owned()
}

#[test]
fn should_preserve_heading_styling_after_inline_code() {
    let joined = render_lines("### Why `sourceInfo` should not be optional", 80).join("\n");
    assert!(joined.contains("\x1b[33m"));
    let chunk = preceding_chunk(&joined, "should not be optional");
    assert!(chunk.contains("\x1b[1m"), "{chunk}");
    assert!(chunk.contains("\x1b[36m"), "{chunk}");
}

#[test]
fn should_preserve_heading_styling_after_inline_code_for_h1() {
    let joined = render_lines("# Title with `code` inside", 80).join("\n");
    let chunk = preceding_chunk(&joined, "inside");
    assert!(chunk.contains("\x1b[1m"), "{chunk}");
    assert!(chunk.contains("\x1b[36m"), "{chunk}");
    assert!(chunk.contains("\x1b[4m"), "{chunk}");
}

#[test]
fn should_not_leak_h1_underline_into_padding_when_inline_code_is_the_last_token() {
    let f = fixture();
    let mut md = markdown(&f, "# Important distinction from `open()`");
    let lines = md.render(80);
    let rendered_line = &lines[0];
    let content_width = strip_ansi(rendered_line).trim_end().chars().count();
    assert!(content_width > 0);
    let cells = cell_styles(rendered_line);
    assert_eq!(cells.len(), 80);
    for (col, (_, cell)) in cells.iter().enumerate().skip(content_width) {
        assert!(
            !cell.underline,
            "Expected no underline in padding at col {col}"
        );
    }
}

#[test]
fn should_preserve_heading_styling_after_bold_text() {
    let joined = render_lines("## Heading with **bold** and more", 80).join("\n");
    let chunk = preceding_chunk(&joined, "and more");
    assert!(chunk.contains("\x1b[1m"), "{chunk}");
    assert!(chunk.contains("\x1b[36m"), "{chunk}");
}

#[test]
fn should_render_double_tilde_text_as_strikethrough() {
    let lines = render_lines("Use ~~strikethrough~~ here", 80);
    let joined = lines.join("\n");
    let joined_plain = joined_plain(&lines);
    assert!(joined.contains("\x1b[9m"));
    assert!(joined_plain.contains("strikethrough"));
    assert!(!joined_plain.contains("~~strikethrough~~"));
}

#[test]
fn should_keep_single_tilde_text_as_plain_text() {
    let lines = render_lines("Use ~strikethrough~ literally", 80);
    assert!(joined_plain(&lines).contains("~strikethrough~"));
    assert!(!lines.join("\n").contains("\x1b[9m"));
}

#[test]
fn should_not_start_the_next_line_with_a_space_or_carry_styles_into_padding() {
    let f = fixture();
    let mut md = markdown_with(
        &f,
        "aaaa **bold** next ~~strk~~ more words",
        1,
        default_markdown_theme(),
        Some(DefaultTextStyle {
            bg_color: Some(Rc::new(|text: &str| format!("\x1b[44m{text}\x1b[49m"))),
            ..Default::default()
        }),
        None,
    );
    assert_eq!(
        md.render(11).to_vec(),
        strs(&[
            "\x1b[44m aaaa \x1b[1mbold\x1b[22m \x1b[49m",
            "\x1b[44m next \x1b[9mstrk\x1b[29m \x1b[49m",
            "\x1b[44m more      \x1b[49m",
            "\x1b[44m words     \x1b[49m",
        ])
    );
}

fn tag_theme() -> MarkdownTheme {
    MarkdownTheme {
        bold: Rc::new(|text: &str| format!("<b>{text}</b>")),
        italic: Rc::new(|text: &str| format!("<i>{text}</i>")),
        ..default_markdown_theme()
    }
}

fn render_tagged(text: &str) -> Vec<String> {
    let f = fixture();
    let mut md = markdown_with(&f, text, 0, tag_theme(), None, None);
    md.render(80)
        .iter()
        .map(|line| line.trim_end().to_owned())
        .collect()
}

#[test]
fn renders_emphasis_delimited_next_to_cjk_punctuation() {
    assert_eq!(
        render_tagged("**这是测试。**后面"),
        strs(&["<b>这是测试。</b>后面"])
    );
    assert_eq!(
        render_tagged("**一句话说清：**一台机器"),
        strs(&["<b>一句话说清：</b>一台机器"])
    );
    assert_eq!(
        render_tagged("**要点到此为止。**20 小时"),
        strs(&["<b>要点到此为止。</b>20 小时"])
    );
    assert_eq!(
        render_tagged("字**「引用」**字"),
        strs(&["字<b>「引用」</b>字"])
    );
    assert_eq!(render_tagged("*斜体。*后面"), strs(&["<i>斜体。</i>后面"]));
}

#[test]
fn keeps_commonmark_flanking_rules_for_non_cjk_text() {
    assert_eq!(
        render_tagged("**end.**Then next"),
        strs(&["**end.**Then next"])
    );
}

fn linked_output(f: &Fixture, source: &str, width: i64) -> String {
    markdown(f, source).render(width).join("")
}

#[test]
fn should_stop_bare_urls_at_cjk_punctuation_and_preserve_the_following_text() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    for punctuation in "。，；：！？、“”‘’（）【】《》「」『』…—·・〈〉［］｛｝．｡｢｣､･".chars()
    {
        for url in [
            "https://example.com",
            "https://example.com/中文?q=搜索#片段",
            "www.example.com",
        ] {
            let source = format!("{url}{punctuation}后面的中文");
            let output = linked_output(&f, &source, 160);
            let href = if url.starts_with("www.") {
                format!("http://{url}")
            } else {
                url.to_owned()
            };
            assert!(
                output.contains(&format!("\x1b]8;;{href}\x1b\\")),
                "{source}"
            );
            assert!(
                strip_ansi(&output).contains(&format!("\x1b]8;;\x1b\\{punctuation}后面的中文")),
                "{source}"
            );
            assert_eq!(strip_ansi(&strip_osc8(&output)).trim_end(), source);
        }
    }
}

#[test]
fn should_preserve_chinese_characters_without_punctuation_in_bare_urls() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    for url in [
        "https://example.com紧接着中文",
        "https://example.com/中文?q=搜索#片段",
        "https://example.com/テストー한글",
    ] {
        let output = linked_output(&f, url, 160);
        assert!(output.contains(&format!("\x1b]8;;{url}\x1b\\")), "{url}");
    }
}

#[test]
fn should_preserve_cjk_punctuation_in_explicit_links_and_angle_autolinks() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    let url = "https://example.com/中文，路径·テスト・한글…—。";
    for source in [format!("[文档]({url})"), format!("<{url}>")] {
        let output = linked_output(&f, &source, 160);
        assert!(output.contains(&format!("\x1b]8;;{url}\x1b\\")), "{source}");
    }
}

#[test]
fn should_preserve_english_punctuation_trimming_before_chinese_punctuation() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    let output = linked_output(&f, "https://example.com.，后面的中文", 160);
    assert!(output.contains("\x1b]8;;https://example.com\x1b\\"));
    assert!(strip_ansi(&output).contains("\x1b]8;;\x1b\\.，后面的中文"));
}

#[test]
fn should_not_hyperlink_a_bare_url_that_runs_into_a_very_long_line() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    let url = format!("https://example.com/path,data:{}", "x".repeat(20_000));
    let output = linked_output(&f, &url, 80);
    assert!(!output.contains("\x1b]8;"));
    assert!(output.len() < 3 * url.len());
    let squeezed: String = strip_ansi(&output)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    assert_eq!(squeezed, url);
}

#[test]
fn should_not_duplicate_url_for_autolinked_emails() {
    let f = fixture();
    set_capabilities(&f, None, false, false);
    let joined = joined_plain(&markdown(&f, "Contact user@example.com for help").render(80));
    assert!(joined.contains("user@example.com"));
    assert!(!joined.contains("mailto:"));
}

#[test]
fn should_not_duplicate_url_for_bare_urls() {
    let f = fixture();
    set_capabilities(&f, None, false, false);
    let joined = joined_plain(&markdown(&f, "Visit https://example.com for more").render(80));
    assert_eq!(joined.matches("https://example.com").count(), 1);
}

#[test]
fn should_show_url_in_parentheses_when_hyperlinks_are_not_supported() {
    let f = fixture();
    set_capabilities(&f, None, false, false);
    let joined = joined_plain(&markdown(&f, "[click here](https://example.com)").render(80));
    assert!(joined.contains("click here"));
    assert!(joined.contains("(https://example.com)"));
}

#[test]
fn should_show_mailto_url_in_parentheses_when_hyperlinks_are_not_supported() {
    let f = fixture();
    set_capabilities(&f, None, false, false);
    let joined = joined_plain(&markdown(&f, "[Email me](mailto:test@example.com)").render(80));
    assert!(joined.contains("Email me"));
    assert!(joined.contains("(mailto:test@example.com)"));
}

#[test]
fn should_emit_osc_8_hyperlink_sequence_when_terminal_supports_hyperlinks() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    let lines = markdown(&f, "[click here](https://example.com)").render(80);
    let joined = lines.join("");
    assert!(joined.contains("\x1b]8;;https://example.com\x1b\\"));
    assert!(joined.contains("\x1b]8;;\x1b\\"));
    let visible: String = lines
        .iter()
        .map(|line| strip_ansi(&strip_osc8(line)))
        .collect();
    assert!(visible.contains("click here"));
    assert!(!visible.contains("(https://example.com)"));
}

#[test]
fn should_use_osc_8_for_mailto_links_when_terminal_supports_hyperlinks() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    let joined = markdown(&f, "[Email me](mailto:test@example.com)")
        .render(80)
        .join("");
    assert!(joined.contains("\x1b]8;;mailto:test@example.com\x1b\\"));
    assert!(joined.contains("\x1b]8;;\x1b\\"));
}

#[test]
fn should_use_osc_8_for_bare_urls_when_terminal_supports_hyperlinks() {
    let f = fixture();
    set_capabilities(&f, None, false, true);
    let lines = markdown(&f, "Visit https://example.com for more").render(80);
    assert!(lines.join("").contains("\x1b]8;;https://example.com\x1b\\"));
    let visible: String = lines
        .iter()
        .map(|line| strip_ansi(&strip_osc8(line)))
        .collect();
    assert!(!visible.contains("(https://example.com)"));
}

#[test]
fn should_render_content_with_html_like_tags_as_text() {
    let joined = joined_plain(&render_lines(
        "This is text with <thinking>hidden content</thinking> that should be visible",
        80,
    ));
    assert!(joined.contains("hidden content") || joined.contains("<thinking>"));
}

#[test]
fn should_render_html_tags_in_code_blocks_correctly() {
    let joined =
        plain_untrimmed(&render_lines("```html\n<div>Some HTML</div>\n```", 80)).join("\n");
    assert!(joined.contains("<div>") && joined.contains("</div>"));
}

fn render_plain_60(text: &str) -> Vec<String> {
    plain_render(text, 60)
}

#[test]
fn hides_block_and_inline_comments_without_extra_spacing() {
    assert_eq!(
        render_plain_60(
            "## [1.0.0]\n\n<!-- release-notes:start -->\nFixed a bug.\n\nSee <!-- todo: link --> the docs."
        ),
        render_plain_60("## [1.0.0]\n\nFixed a bug.\n\nSee the docs.")
    );
}

#[test]
fn drops_one_blank_line_around_comment_only_blocks() {
    assert_eq!(
        render_plain_60(
            "<!-- start -->\n\n## [1.0.0]\n\n<!-- a -->\n\n- item\n\n<!-- b -->\n\n## [0.9.0]\n\n<!-- end -->"
        ),
        render_plain_60("## [1.0.0]\n\n- item\n\n## [0.9.0]")
    );
}

#[test]
fn hides_multi_line_and_unclosed_comments() {
    assert_eq!(
        render_plain_60("<!--\nmulti\nline\n-->\ntext"),
        render_plain_60("text")
    );
    assert_eq!(
        render_plain_60("text\n\n<!-- streaming"),
        render_plain_60("text")
    );
}

#[test]
fn hides_comments_in_blockquotes_and_list_items() {
    assert_eq!(
        render_plain_60(
            "> q\n>\n> <!-- c -->\n>\n> r\n\n- a\n\n  <!-- c -->\n\n  b\n- <!-- c --> item"
        ),
        render_plain_60("> q\n>\n> r\n\n- a\n\n  b\n- item")
    );
}

#[test]
fn keeps_other_html_and_the_text_after_a_comment_in_a_block() {
    assert_eq!(
        render_plain_60("with <tag> markers"),
        strs(&["with <tag> markers"])
    );
    assert_eq!(
        render_plain_60("<!-- c --> trailing text"),
        strs(&["trailing text"])
    );
    assert_eq!(
        render_plain_60("<div>\n<!-- c -->a</div>"),
        strs(&["<div>", "a</div>"])
    );
}

#[test]
fn stabilizes_partial_closing_fence_rendering() {
    let cases: [(&str, &[&str]); 6] = [
        (
            "```ts\nconst x = 1;\n``",
            &["```ts", "  const x = 1;", "```"],
        ),
        (
            "```md\nnot a closing fence:\n``\n```",
            &["```md", "  not a closing fence:", "  ``", "```"],
        ),
        ("```ts\n``", &["```ts", "", "```"]),
        ("````\n```", &["```", "", "```"]),
        ("~~~~~\n~~~~", &["```", "", "```"]),
        (
            "```md\nnot a closing fence:\n``\n```\n\nafter",
            &[
                "```md",
                "  not a closing fence:",
                "  ``",
                "```",
                "",
                "after",
            ],
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(plain_render(input, 80), strs(expected), "{input:?}");
    }
    let partial = render_lines("```ts\nconst x = 1;\n``", 80);
    let complete = render_lines("```ts\nconst x = 1;\n```", 80);
    assert_eq!(partial.len(), complete.len());
}
