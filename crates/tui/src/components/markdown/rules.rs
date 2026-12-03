//! Ported from `marked` 18.0.11. Copyright and license: see `lexer.rs` in this module.

use regress::Regex;

use super::rules_data as data;
use crate::js;

macro_rules! rule {
    ($name:ident, $pattern:expr, $flags:literal) => {
        pub(super) fn $name() -> &'static Regex {
            js::regex!($pattern, $flags)
        }
    };
}

macro_rules! indent_rule {
    ($name:ident, $flags:literal, $head:literal, $tail:literal) => {
        pub(super) fn $name(indent: usize) -> &'static Regex {
            match indent.saturating_sub(1).min(3) {
                0 => js::regex!(concat!($head, "0", $tail), $flags),
                1 => js::regex!(concat!($head, "1", $tail), $flags),
                2 => js::regex!(concat!($head, "2", $tail), $flags),
                _ => js::regex!(concat!($head, "3", $tail), $flags),
            }
        }
    };
}

rule!(block_newline, data::BLOCK_NEWLINE, "");
rule!(block_code, data::BLOCK_CODE, "");
rule!(block_fences, data::BLOCK_FENCES, "");
rule!(block_hr, data::BLOCK_HR, "");
rule!(block_heading, data::BLOCK_HEADING, "");
rule!(block_blockquote, data::BLOCK_BLOCKQUOTE, "");
rule!(block_list, data::BLOCK_LIST, "");
rule!(block_html, data::BLOCK_HTML, "i");
rule!(block_def, data::BLOCK_DEF, "");
rule!(block_table, data::BLOCK_TABLE, "");
rule!(block_lheading, data::BLOCK_LHEADING, "");
rule!(block_paragraph, data::BLOCK_PARAGRAPH, "");
rule!(block_text, data::BLOCK_TEXT, "");

rule!(inline_backpedal, data::INLINE_BACKPEDAL, "");
rule!(inline_any_punctuation, data::INLINE_ANY_PUNCTUATION, "u");
rule!(inline_autolink, data::INLINE_AUTOLINK, "");
rule!(inline_block_skip, data::INLINE_BLOCK_SKIP, "");
rule!(inline_br, data::INLINE_BR, "");
rule!(inline_code, data::INLINE_CODE, "");
rule!(inline_escape, data::INLINE_ESCAPE, "");
rule!(inline_link, data::INLINE_LINK, "");
rule!(inline_nolink, data::INLINE_NOLINK, "");
rule!(inline_punctuation, data::INLINE_PUNCTUATION, "u");
rule!(inline_reflink, data::INLINE_REFLINK, "");
rule!(inline_reflink_search, data::INLINE_REFLINK_SEARCH, "");
rule!(inline_tag, data::INLINE_TAG, "");
rule!(inline_text, data::INLINE_TEXT, "");
rule!(inline_url, data::INLINE_URL, "");
rule!(inline_em_strong_ldelim, data::INLINE_EM_STRONG_LDELIM, "u");

rule!(code_remove_indent, r"^(?: {1,4}| {0,3}\t)", "m");
rule!(output_link_replace, r"\\([\[\]])", "");
rule!(indent_code_compensation, r"^(\s+)(?:```)", "");
rule!(beginning_space, r"^\s+", "");
rule!(ending_hash, r"#$", "");
rule!(ending_space_char, r" $", "");
rule!(starting_space_char, r"^ ", "");
rule!(non_space_char, r"[^ ]", "");
rule!(blank_line, r"^[ \t]*$", "");
rule!(double_blank_line, r"\n[ \t]*\n[ \t]*$", "");
rule!(blockquote_start, r"^ {0,3}>", "");
rule!(
    blockquote_setext_replace,
    r"\n {0,3}((?:=+|-+) *)(?=\n|$)",
    ""
);
rule!(blockquote_setext_replace2, r"^ {0,3}>[ \t]?", "m");
rule!(list_is_task, r"^\[[ xX]\] +\S", "");
rule!(list_replace_task, r"^\[[ xX]\] +", "");
rule!(list_task_checkbox, r"\[[ xX]\]", "");
rule!(any_line, r"\n.*\n", "");
rule!(href_brackets, r"^<(.*)>$", "");
rule!(table_delimiter, r"[:|]", "");
rule!(table_align_chars, r"^\||\| *$", "");
rule!(table_row_blank_line, r"\n[ \t]*$", "");
rule!(start_a_tag, r"^<a ", "i");
rule!(end_a_tag, r"^</a>", "i");
rule!(start_pre_script_tag, r"^<(pre|code|kbd|script)(\s|>)", "i");
rule!(end_pre_script_tag, r"^</(pre|code|kbd|script)(\s|>)", "i");
rule!(start_angle_bracket, r"^<", "");
rule!(end_angle_bracket, r">$", "");
rule!(unicode_alpha_numeric, r"[\p{L}\p{N}]", "u");
rule!(multiple_space, r"\s+", "");
rule!(carriage_return, r"\r\n|\r", "");

indent_rule!(
    next_bullet_regex,
    "",
    r"^ {0,",
    r"}(?:[*+-]|\d{1,9}[.)])((?:[ \t][^\n]*)?(?:\n|$))"
);
indent_rule!(
    hr_regex,
    "",
    r"^ {0,",
    r"}((?:- *){3,}|(?:_ *){3,}|(?:\* *){3,})(?:\n+|$)"
);
indent_rule!(fences_begin_regex, "", r"^ {0,", r"}(?:```|~~~)");
indent_rule!(heading_begin_regex, "", r"^ {0,", r"}#");
indent_rule!(html_begin_regex, "i", r"^ {0,", r"}<(?:[a-z].*>|!--)");
indent_rule!(blockquote_begin_regex, "", r"^ {0,", r"}>");

pub(super) fn list_item_regex(bull: &str) -> Regex {
    // INFALLIBLE: bull is built from an escaped bullet character or a digit run plus an escaped delimiter.
    Regex::new(&format!("^( {{0,3}}{bull})((?:[\t ][^\\n]*)?(?:\\n|$))"))
        .expect("valid list item regex")
}
