//! Ported from `marked` 18.0.11. Copyright and license: see `lexer.rs` in this module.

use super::cjk;
use super::helpers::{
    advance, exec, exec_all, find_closing_bracket, prefix, replace_all, rtrim, search, substring,
    test, trim,
};
use super::latex_ext;
use super::lexer::Lexer;
use super::rules;
use super::token::{Kind, TokId, Token};
use crate::js;
use crate::utils::CJK_PUNCTUATION_PATTERN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Prev {
    None,
    Char(char),
    LowSurrogate,
}

impl Prev {
    fn of(raw: &str) -> Self {
        match raw.chars().next_back() {
            None => Prev::None,
            Some(ch) if ch.len_utf16() == 2 => Prev::LowSurrogate,
            Some(ch) => Prev::Char(ch),
        }
    }

    fn test(self, regex: &regress::Regex) -> bool {
        match self {
            Prev::Char(ch) => test(regex, ch.encode_utf8(&mut [0; 4])),
            _ => false,
        }
    }
}

fn is_prev_char_cjk(prev: Prev, masked: &str, src: &str) -> bool {
    let mut prev_is_cjk = prev.test(cjk::cjk_punctuation());
    if !prev_is_cjk && prev != Prev::None {
        let prev_index = masked.len().saturating_sub(src.len());
        if prev_index >= 1
            && let Some(before) = masked.get(..prev_index)
        {
            let mut chars = before.chars().rev();
            let mut current = chars.next();
            if let Some(ch) = current
                && ('\u{fe00}'..='\u{fe0e}').contains(&ch)
                && let Some(earlier) = chars.next()
            {
                current = Some(earlier);
            }
            if let Some(ch) = current {
                prev_is_cjk = if ch.len_utf16() == 2 {
                    ('\u{e0100}'..='\u{e01ef}').contains(&ch)
                        || test(cjk::cjk_test(), ch.encode_utf8(&mut [0; 4]))
                } else {
                    test(cjk::cjk_test(), ch.encode_utf8(&mut [0; 4]))
                };
            }
        }
    }
    prev_is_cjk
}

fn first_group<'t>(found: &super::helpers::Captures<'t>, last: usize) -> Option<&'t str> {
    (1..=last).find_map(|index| found.get(index).filter(|value| !value.is_empty()))
}

fn is_cjk_adjacent(found: &super::helpers::Captures<'_>, clipped: &str) -> bool {
    if !(found.has(1) || found.has(2) || found.has(3) || found.has(4)) {
        return false;
    }
    let Some(before) = found.whole().chars().next() else {
        return false;
    };
    let after = clipped
        .get(found.end()..)
        .and_then(|rest| rest.chars().next());
    test(cjk::cjk_test(), before.encode_utf8(&mut [0; 4]))
        || after.is_some_and(|ch| test(cjk::cjk_test(), ch.encode_utf8(&mut [0; 4])))
}

impl Lexer {
    fn mask_reflink(&self, match0: &str) -> String {
        let ref_start = match0.rfind('[').unwrap_or(0);
        let key = substring(match0, ref_start + 1, match0.len().saturating_sub(1));
        if !self.links.contains_key(key) {
            return match0.to_owned();
        }
        if ref_start > 1 && !match0.starts_with('!') {
            let text = substring(match0, 1, ref_start - 1);
            if self.link_in_text(text) {
                return format!(
                    "[{}][{}]",
                    self.mask_reflinks(text),
                    "a".repeat(match0.len().saturating_sub(ref_start + 2))
                );
            }
        }
        format!("[{}]", "a".repeat(match0.len().saturating_sub(2)))
    }

    fn mask_reflinks(&self, text: &str) -> String {
        replace_all(rules::inline_reflink_search(), text, |found| {
            self.mask_reflink(found.whole())
        })
    }

    fn link_in_text(&self, text: &str) -> bool {
        if !text.contains('[') {
            return false;
        }
        for found in exec_all(rules::inline_block_skip(), text) {
            let preceded_by_bang = found.start() > 0 && text.as_bytes()[found.start() - 1] == b'!';
            if test(rules::inline_link(), found.whole()) && !preceded_by_bang {
                return true;
            }
        }
        for found in exec_all(rules::inline_reflink_search(), text) {
            let match0 = found.whole();
            let ref_start = match0.rfind('[').unwrap_or(0);
            let key = substring(match0, ref_start + 1, match0.len().saturating_sub(1));
            if match0.starts_with('!') || !self.links.contains_key(key) {
                continue;
            }
            if ref_start > 1 && self.link_in_text(substring(match0, 1, ref_start - 1)) {
                continue;
            }
            return true;
        }
        false
    }

    pub(super) fn inline_tokens(&mut self, src: &str, tokens: &mut Vec<TokId>) {
        let mut masked = src.to_owned();
        if src.contains('[') {
            masked = self.mask_reflinks(&masked);
        }
        masked = replace_all(rules::inline_any_punctuation(), &masked, |found| {
            "+".repeat(found.whole().len())
        });
        masked = replace_all(rules::inline_block_skip(), &masked, |found| {
            format!("[{}]", "a".repeat(found.whole().len().saturating_sub(2)))
        });

        let mut src = src;
        let mut keep_prev = false;
        let mut prev = Prev::None;
        let mut src_length = usize::MAX;
        while !src.is_empty() {
            if src.len() < src_length {
                src_length = src.len();
            } else {
                break;
            }

            if !keep_prev {
                prev = Prev::None;
            }
            keep_prev = false;

            if let Some(token) = latex_ext::tokenize_inline_latex(src) {
                src = advance(src, token.raw.len());
                let id = self.push(token);
                tokens.push(id);
                continue;
            }

            if let Some(id) = self.escape(src) {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if let Some(id) = self.tag(src) {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if let Some(id) = self.link(src) {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if let Some(id) = self.reflink(src) {
                src = advance(src, self.arena[id].raw.len());
                let last = tokens.last().copied();
                if self.arena[id].kind == Kind::Text
                    && let Some(last) = last.filter(|last| self.arena[*last].kind == Kind::Text)
                {
                    let (raw, text) = (self.arena[id].raw.clone(), self.arena[id].text.clone());
                    self.arena[last].raw.push_str(&raw);
                    self.arena[last].text.push_str(&text);
                } else {
                    tokens.push(id);
                }
                continue;
            }

            if let Some(id) = self.em_strong(src, &masked, prev) {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if let Some(id) = self.codespan(src) {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if let Some(found) = exec(rules::inline_br(), src) {
                let id = self.push(Token::new(Kind::Br, found.whole()));
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if let Some(id) = self.del(src) {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if let Some(id) = self.autolink(src) {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            if !self.state.in_link
                && let Some(id) = self.url(src)
            {
                src = advance(src, self.arena[id].raw.len());
                tokens.push(id);
                continue;
            }

            let mut cut_src = src;
            let first_len = src.chars().next().map_or(0, char::len_utf8);
            if let Some(start_index) = latex_ext::start_inline(&src[first_len..]) {
                cut_src = prefix(src, first_len + start_index);
            }
            if let Some(found) = exec(rules::inline_text(), cut_src) {
                let raw = found.whole().to_owned();
                src = advance(src, raw.len());
                if !raw.ends_with('_') {
                    prev = Prev::of(&raw);
                }
                keep_prev = true;
                let last = tokens.last().copied();
                if let Some(last) = last.filter(|last| self.arena[*last].kind == Kind::Text) {
                    self.arena[last].raw.push_str(&raw);
                    self.arena[last].text.push_str(&raw);
                } else {
                    let id = self.push(Token::with_text(Kind::Text, raw.clone(), raw));
                    tokens.push(id);
                }
                continue;
            }

            break;
        }
    }

    fn escape(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::inline_escape(), src)?;
        Some(self.push(Token::with_text(Kind::Escape, found.whole(), found.str(1))))
    }

    fn tag(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::inline_tag(), src)?;
        let whole = found.whole();
        if !self.state.in_link && test(rules::start_a_tag(), whole) {
            self.state.in_link = true;
        } else if self.state.in_link && test(rules::end_a_tag(), whole) {
            self.state.in_link = false;
        }
        if !self.state.in_raw_block && test(rules::start_pre_script_tag(), whole) {
            self.state.in_raw_block = true;
        } else if self.state.in_raw_block && test(rules::end_pre_script_tag(), whole) {
            self.state.in_raw_block = false;
        }
        Some(self.push(Token::with_text(Kind::Html, whole, whole)))
    }

    fn output_link(
        &mut self,
        label: &str,
        is_image: bool,
        href: String,
        title: String,
        raw: &str,
    ) -> Option<TokId> {
        let text = replace_all(rules::output_link_replace(), label, |found| {
            found.str(1).to_owned()
        });

        self.state.in_link = true;
        let outer_link_emitted = self.state.link_emitted;
        let outer_in_raw_block = self.state.in_raw_block;
        self.state.link_emitted = false;
        let mut children = Vec::new();
        self.inline_tokens(&text, &mut children);
        let text_has_link = self.state.link_emitted;
        self.state.link_emitted = outer_link_emitted;
        self.state.in_link = false;

        if !is_image {
            if text_has_link {
                self.state.in_raw_block = outer_in_raw_block;
                return None;
            }
            self.state.link_emitted = true;
        }

        let mut token =
            Token::with_text(if is_image { Kind::Image } else { Kind::Link }, raw, text);
        token.href = href;
        token.title = title;
        token.tokens = children;
        Some(self.push(token))
    }

    fn link(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::inline_link(), src)?;
        let mut cap0 = found.whole().to_owned();
        let cap1 = found.str(1).to_owned();
        let mut cap2 = found.str(2).to_owned();
        let mut cap3 = found.get(3).map(str::to_owned);

        let trimmed_url = trim(&cap2).to_owned();
        if test(rules::start_angle_bracket(), &trimmed_url) {
            if !test(rules::end_angle_bracket(), &trimmed_url) {
                return None;
            }
            let rtrim_slash = rtrim(&trimmed_url[..trimmed_url.len() - 1], '\\');
            if (trimmed_url.len() - rtrim_slash.len()).is_multiple_of(2) {
                return None;
            }
        } else {
            let last_paren_index = find_closing_bracket(&cap2, b'(', b')');
            if last_paren_index == -2 {
                return None;
            }
            if last_paren_index > -1 {
                let last_paren_index = last_paren_index as usize;
                let start = if cap0.starts_with('!') { 5 } else { 4 };
                let link_len = start + cap1.len() + last_paren_index;
                cap2 = prefix(&cap2, last_paren_index).to_owned();
                cap0 = trim(prefix(&cap0, link_len)).to_owned();
                cap3 = Some(String::new());
            }
        }
        let mut href = cap2;
        let title = match cap3.as_deref() {
            Some(title) if !title.is_empty() => substring(title, 1, title.len() - 1).to_owned(),
            _ => String::new(),
        };

        href = trim(&href).to_owned();
        if test(rules::start_angle_bracket(), &href) {
            href = substring(&href, 1, href.len() - 1).to_owned();
        }
        let href = if href.is_empty() {
            href
        } else {
            self.any_punctuation_unescape(&href)
        };
        let title = if title.is_empty() {
            title
        } else {
            self.any_punctuation_unescape(&title)
        };
        let is_image = cap0.starts_with('!');
        self.output_link(&cap1, is_image, href, title, &cap0)
    }

    fn reflink(&mut self, src: &str) -> Option<TokId> {
        let found =
            exec(rules::inline_reflink(), src).or_else(|| exec(rules::inline_nolink(), src))?;
        let label = if found.has(2) {
            found.str(2)
        } else {
            found.str(1)
        };
        let link_string = rules::multiple_space().replace_all(label, " ");
        let Some(link) = self.links.get(&link_string.to_lowercase()).cloned() else {
            let text = found
                .whole()
                .chars()
                .next()
                .map(String::from)
                .unwrap_or_default();
            return Some(self.push(Token::with_text(Kind::Text, text.clone(), text)));
        };
        let whole = found.whole().to_owned();
        let cap1 = found.str(1).to_owned();
        let is_image = whole.starts_with('!');
        self.output_link(&cap1, is_image, link.href, link.title, &whole)
    }

    fn em_strong(&mut self, src: &str, masked: &str, prev: Prev) -> Option<TokId> {
        let found = exec(rules::inline_em_strong_ldelim(), src)?;
        if !(found.has(1) || found.has(2) || found.has(3) || found.has(4)) {
            return None;
        }
        if found.has(4) && prev.test(rules::unicode_alpha_numeric()) {
            return None;
        }
        let next_char = if found.has(1) {
            found.str(1)
        } else {
            found.str(3)
        };
        let prev_is_cjk = is_prev_char_cjk(prev, masked, src);
        if !(next_char.is_empty()
            || prev == Prev::None
            || prev.test(rules::inline_punctuation())
            || prev_is_cjk
            || test(cjk::cjk_test(), next_char))
        {
            return None;
        }

        let whole = found.whole();
        let l_length = whole.chars().count() - 1;
        let mut delim_total = l_length as isize;
        let mut mid_delim_total: isize = 0;
        let delim_char = whole.chars().next()?;
        let prev_char_is_same_delimiter = prev == Prev::Char(delim_char);
        let end_regex = if delim_char == '*' {
            cjk::rdelim_ast_gfm()
        } else {
            cjk::rdelim_und()
        };
        let clipped = masked.get(masked.len().saturating_sub(src.len()) + l_length..)?;

        for right in exec_all(end_regex, clipped) {
            let Some(r_delim) = first_group(&right, 6) else {
                continue;
            };
            let mut r_length = r_delim.chars().count() as isize;
            let cjk_adjacent = is_cjk_adjacent(&right, clipped);
            let is_left_only = right.has(3) || right.has(4);
            let is_both = right.has(5) || right.has(6);
            if is_left_only && !cjk_adjacent {
                delim_total += r_length;
                continue;
            }
            if is_both || cjk_adjacent {
                if l_length % 3 != 0 && (l_length as isize + r_length) % 3 == 0 {
                    mid_delim_total += r_length;
                    continue;
                }
                if prev_char_is_same_delimiter && is_both {
                    break;
                }
            }
            delim_total -= r_length;
            if delim_total > 0 {
                continue;
            }
            r_length = r_length
                .min(r_length + delim_total + mid_delim_total)
                .max(0);
            let last_char_length = right.whole().chars().next().map_or(0, char::len_utf8);
            let end = l_length + right.start() + last_char_length + r_length as usize;
            let raw = prefix(src, end).to_owned();
            let (kind, trim_len) = if (l_length as isize).min(r_length) % 2 != 0 {
                (Kind::Em, 1)
            } else {
                (Kind::Strong, 2)
            };
            let text = substring(&raw, trim_len, raw.len().saturating_sub(trim_len)).to_owned();
            let mut children = Vec::new();
            self.inline_tokens(&text, &mut children);
            let mut token = Token::with_text(kind, raw, text);
            token.tokens = children;
            return Some(self.push(token));
        }
        None
    }

    fn codespan(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::inline_code(), src)?;
        let mut text = found.str(2).replace('\n', " ");
        let has_non_space = test(rules::non_space_char(), &text);
        let has_space_on_both_ends =
            test(rules::starting_space_char(), &text) && test(rules::ending_space_char(), &text);
        if has_non_space && has_space_on_both_ends {
            text = substring(&text, 1, text.len() - 1).to_owned();
        }
        Some(self.push(Token::with_text(Kind::Codespan, found.whole(), text)))
    }

    fn del(&mut self, src: &str) -> Option<TokId> {
        let found = exec(
            js::regex!(
                r"^(~~)(?=[^\s~])((?:\\.|[^\\])*?(?:\\.|[^\s~\\]))\1(?=[^~]|$)",
                ""
            ),
            src,
        )?;
        let text = found.str(2).to_owned();
        let mut children = Vec::new();
        self.inline_tokens(&text, &mut children);
        let mut token = Token::with_text(Kind::Del, found.whole(), text);
        token.tokens = children;
        Some(self.push(token))
    }

    fn autolink(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::inline_autolink(), src)?;
        let text = found.str(1).to_owned();
        let href = if found.str(2) == "@" {
            format!("mailto:{text}")
        } else {
            text.clone()
        };
        Some(self.link_token(found.whole(), text, href))
    }

    fn link_token(&mut self, raw: &str, text: String, href: String) -> TokId {
        let child = self.push(Token::with_text(Kind::Text, text.clone(), text.clone()));
        let mut token = Token::with_text(Kind::Link, raw, text);
        token.href = href;
        token.tokens = vec![child];
        self.push(token)
    }

    fn base_url(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::inline_url(), src)?;
        let (raw, text, href);
        if found.str(2) == "@" {
            raw = found.whole().to_owned();
            text = raw.clone();
            href = format!("mailto:{text}");
        } else {
            let mut current = found.whole().to_owned();
            loop {
                let previous = current.clone();
                current = exec(rules::inline_backpedal(), &current)
                    .map(|found| found.whole().to_owned())
                    .unwrap_or_default();
                if previous == current {
                    break;
                }
            }
            raw = current.clone();
            text = current.clone();
            href = if found.str(1) == "www." {
                format!("http://{current}")
            } else {
                current
            };
        }
        Some(self.link_token(&raw, text, href))
    }

    fn url(&mut self, src: &str) -> Option<TokId> {
        let id = self.base_url(src)?;
        let raw = self.arena[id].raw.clone();
        match search(js::regex!(CJK_PUNCTUATION_PATTERN, "u"), &raw) {
            None => Some(id),
            Some(index) => self.base_url(&raw[..index]),
        }
    }
}
