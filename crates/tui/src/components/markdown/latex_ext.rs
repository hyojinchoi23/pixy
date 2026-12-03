use regress::Regex;

use super::helpers::{exec, test};
use super::token::{Kind, Token};
use crate::js;

fn is_escaped(source: &str, index: usize) -> bool {
    let bytes = source.as_bytes();
    let mut backslashes = 0;
    let mut position = index;
    while position > 0 && bytes[position - 1] == b'\\' {
        backslashes += 1;
        position -= 1;
    }
    backslashes % 2 == 1
}

fn find_closing_delimiter(source: &str, closing: &str, start: usize) -> Option<usize> {
    let mut from = start;
    loop {
        let index = from + source.get(from..)?.find(closing)?;
        if !is_escaped(source, index) {
            return Some(index);
        }
        from = index + closing.len();
    }
}

fn looks_like_pending_dollar_math(source: &str) -> bool {
    js::regex!(r"\\[A-Za-z]+|[_^=+*/<>()[\]|±≤≥≠≈∈→⇒∞∫∑√-]", "")
        .find(source)
        .is_some()
}

fn regex_test(regex: &Regex, text: &str) -> bool {
    test(regex, text)
}

pub(super) fn tokenize_inline_latex(source: &str) -> Option<Token> {
    let (opening, closing) = if source.starts_with("$$") {
        ("$$", "$$")
    } else if source.starts_with("\\(") {
        ("\\(", "\\)")
    } else if source.starts_with("\\[") {
        ("\\[", "\\]")
    } else if source.starts_with('$') && !regex_test(js::regex!(r"^\$\s", ""), source) {
        ("$", "$")
    } else {
        return None;
    };

    let closing_index = find_closing_delimiter(source, closing, opening.len());
    if let Some(closing_index) = closing_index
        && opening == "$"
    {
        let inner = &source[opening.len()..closing_index];
        let after = &source[closing_index + 1..];
        if regex_test(js::regex!(r"\s$", ""), inner)
            || regex_test(js::regex!(r"^\d", ""), after)
            || (regex_test(
                js::regex!(r"^[A-Z_][A-Z0-9_]*(?:[^A-Za-z0-9_\s])?$", ""),
                inner,
            ) && regex_test(js::regex!(r"^[A-Za-z_][A-Za-z0-9_]*", ""), after))
            || inner.contains('`')
        {
            return None;
        }
    }

    let Some(closing_index) = closing_index else {
        let pending_source = &source[opening.len()..];
        if opening.starts_with('\\')
            || (!regex_test(js::regex!(r"^\d", ""), pending_source)
                && !pending_source.contains('\n')
                && looks_like_pending_dollar_math(pending_source))
        {
            let mut token = Token::with_text(Kind::Latex, source, pending_source);
            token.pending = true;
            return Some(token);
        }
        return None;
    };

    let text = &source[opening.len()..closing_index];
    if text.is_empty() || text.contains('\n') {
        return None;
    }
    let raw = &source[..closing_index + closing.len()];
    Some(Token::with_text(Kind::Latex, raw, text))
}

const TABLE_DELIMITER_ROW: &str =
    r"^ {0,3}\|?[ \t]*:?-+:?[ \t]*(?:\|[ \t]*:?-+:?[ \t]*)*\|?[ \t]*$";

fn contains_table_start(source: &str) -> bool {
    let lines: Vec<&str> = source.split('\n').collect();
    for index in 0..lines.len().saturating_sub(1) {
        let delimiter_row = lines[index + 1];
        if (delimiter_row.contains('|') || lines[index].contains('|'))
            && test(js::regex!(TABLE_DELIMITER_ROW, ""), delimiter_row)
        {
            return true;
        }
    }
    false
}

pub(super) fn tokenize_block_latex(source: &str) -> Option<Token> {
    if let Some(found) = exec(
        js::regex!(r"^ {0,3}\$\$[ \t]*(?:\n)?([\s\S]*?)\$\$[ \t]*(?:\n|$)", ""),
        source,
    ) && found.has(1)
        && !contains_table_start(found.str(1))
    {
        return Some(Token::with_text(
            Kind::LatexBlock,
            found.whole(),
            super::helpers::trim(found.str(1)),
        ));
    }

    if let Some(found) = exec(
        js::regex!(r"^ {0,3}\\\[[ \t]*(?:\n)?([\s\S]*?)\\\][ \t]*(?:\n|$)", ""),
        source,
    ) && found.has(1)
        && !contains_table_start(found.str(1))
    {
        return Some(Token::with_text(
            Kind::LatexBlock,
            found.whole(),
            super::helpers::trim(found.str(1)),
        ));
    }

    if let Some(found) = exec(
        js::regex!(r"^ {0,3}\\\[[ \t]*(?:\n)?([\s\S]*)$", ""),
        source,
    ) && found.has(1)
        && !contains_table_start(found.str(1))
    {
        let mut token = Token::with_text(Kind::LatexBlock, found.whole(), found.str(1));
        token.pending = true;
        return Some(token);
    }

    if let Some(found) = exec(
        js::regex!(r"^ {0,3}\$\$[ \t]*(?:\n)?([\s\S]*)$", ""),
        source,
    ) && found.has(1)
        && looks_like_pending_dollar_math(found.str(1))
        && !contains_table_start(found.str(1))
    {
        let mut token = Token::with_text(Kind::LatexBlock, found.whole(), found.str(1));
        token.pending = true;
        return Some(token);
    }
    None
}

pub(super) fn start_block(source: &str) -> Option<usize> {
    let found = exec(js::regex!(r"(?:^|\n) {0,3}(?:\$\$|\\\[)", ""), source)?;
    Some(found.start() + usize::from(found.whole().starts_with('\n')))
}

pub(super) fn start_inline(source: &str) -> Option<usize> {
    [source.find('$'), source.find("\\("), source.find("\\[")]
        .into_iter()
        .flatten()
        .min()
}
