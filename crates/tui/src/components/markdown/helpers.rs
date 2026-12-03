//! Ported from `marked` 18.0.11. Copyright and license: see `lexer.rs` in this module.

use regress::Regex;

use super::rules;
use crate::js;

pub(super) fn trim(text: &str) -> &str {
    text.trim_matches(js::whitespace)
}

pub(super) fn trim_end(text: &str) -> &str {
    text.trim_end_matches(js::whitespace)
}

pub(super) fn floor_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub(super) fn advance(text: &str, count: usize) -> &str {
    let mut index = count.min(text.len());
    while !text.is_char_boundary(index) {
        index += 1;
    }
    &text[index..]
}

pub(super) fn prefix(text: &str, end: usize) -> &str {
    &text[..floor_boundary(text, end)]
}

pub(super) fn substring(text: &str, start: usize, end: usize) -> &str {
    let end = floor_boundary(text, end);
    let start = floor_boundary(text, start).min(end);
    &text[start..end]
}

pub(super) fn skip_chars(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((index, _)) => &text[index..],
        None => "",
    }
}

pub(super) fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or("")
}

pub(super) struct Captures<'t> {
    text: &'t str,
    found: regress::Match,
}

impl<'t> Captures<'t> {
    pub(super) fn get(&self, index: usize) -> Option<&'t str> {
        self.found.group(index).map(|range| &self.text[range])
    }

    pub(super) fn str(&self, index: usize) -> &'t str {
        self.get(index).unwrap_or("")
    }

    pub(super) fn whole(&self) -> &'t str {
        self.str(0)
    }

    pub(super) fn start(&self) -> usize {
        self.found.start()
    }

    pub(super) fn end(&self) -> usize {
        self.found.end()
    }

    pub(super) fn has(&self, index: usize) -> bool {
        self.get(index).is_some_and(|value| !value.is_empty())
    }
}

pub(super) fn exec<'t>(regex: &Regex, text: &'t str) -> Option<Captures<'t>> {
    regex.find(text).map(|found| Captures { text, found })
}

pub(super) fn exec_all<'r, 't>(
    regex: &'r Regex,
    text: &'t str,
) -> impl Iterator<Item = Captures<'t>> + use<'r, 't> {
    regex
        .find_iter(text)
        .map(move |found| Captures { text, found })
}

pub(super) fn test(regex: &Regex, text: &str) -> bool {
    regex.find(text).is_some()
}

pub(super) fn search(regex: &Regex, text: &str) -> Option<usize> {
    regex.find(text).map(|found| found.start())
}

pub(super) fn replace_all(
    regex: &Regex,
    text: &str,
    with: impl Fn(&Captures<'_>) -> String,
) -> String {
    let mut result = String::with_capacity(text.len());
    let mut last = 0;
    for found in regex.find_iter(text) {
        result.push_str(&text[last..found.start()]);
        let end = found.end();
        let start = found.start();
        let captures = Captures { text, found };
        result.push_str(&with(&captures));
        last = end.max(start);
    }
    result.push_str(&text[last..]);
    result
}

pub(super) fn rtrim(text: &str, ch: char) -> &str {
    text.trim_end_matches(ch)
}

pub(super) fn trim_trailing_blank_lines(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut end = lines.len() as isize - 1;
    while end >= 0 && test(rules::blank_line(), lines[end as usize]) {
        end -= 1;
    }
    if lines.len() as isize - end <= 2 {
        return text.to_owned();
    }
    lines[..(end + 1) as usize].join("\n")
}

pub(super) fn find_closing_bracket(text: &str, open: u8, close: u8) -> isize {
    if !text.as_bytes().contains(&close) {
        return -1;
    }
    let bytes = text.as_bytes();
    let mut level: isize = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 1;
        } else if bytes[index] == open {
            level += 1;
        } else if bytes[index] == close {
            level -= 1;
            if level < 0 {
                return index as isize;
            }
        }
        index += 1;
    }
    if level > 0 {
        return -2;
    }
    -1
}

pub(super) fn expand_tabs(line: &str, indent: usize) -> String {
    let mut column = indent;
    let mut expanded = String::with_capacity(line.len());
    for ch in line.chars() {
        if ch == '\t' {
            let added = 4 - (column % 4);
            expanded.extend(std::iter::repeat_n(' ', added));
            column += added;
        } else {
            expanded.push(ch);
            column += 1;
        }
    }
    expanded
}

pub(super) fn split_cells(table_row: &str, count: Option<usize>) -> Vec<String> {
    let bytes = table_row.as_bytes();
    let mut row = String::with_capacity(table_row.len() + 8);
    let mut last = 0;
    for (offset, byte) in bytes.iter().enumerate() {
        if *byte != b'|' {
            continue;
        }
        let mut escaped = false;
        let mut current = offset;
        while current > 0 {
            current -= 1;
            if bytes[current] == b'\\' {
                escaped = !escaped;
            } else {
                break;
            }
        }
        row.push_str(&table_row[last..offset]);
        if escaped {
            row.push('|');
        } else {
            row.push_str(" |");
        }
        last = offset + 1;
    }
    row.push_str(&table_row[last..]);
    let mut cells: Vec<String> = row.split(" |").map(str::to_owned).collect();
    if trim(&cells[0]).is_empty() {
        cells.remove(0);
    }
    if cells.last().is_some_and(|cell| trim(cell).is_empty()) {
        cells.pop();
    }
    if let Some(count) = count.filter(|count| *count > 0) {
        if cells.len() > count {
            cells.truncate(count);
        } else {
            while cells.len() < count {
                cells.push(String::new());
            }
        }
    }
    cells
        .iter()
        .map(|cell| trim(cell).replace("\\|", "|"))
        .collect()
}
