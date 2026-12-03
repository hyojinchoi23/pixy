//! Lexer and tokenizer ported from `marked` 18.0.11 (`src/Lexer.ts`, `src/Tokenizer.ts`, `src/rules.ts`).
//! Source: <https://github.com/markedjs/marked>.
//!
//! # License information
//!
//! ## Contribution License Agreement
//!
//! If you contribute code to this project, you are implicitly allowing your code
//! to be distributed under the MIT license. You are also implicitly verifying that
//! all code is your original work. `</legalese>`
//!
//! ## Marked
//!
//! Copyright (c) 2018+, MarkedJS (https://github.com/markedjs/)
//! Copyright (c) 2011-2018, Christopher Jeffrey (https://github.com/chjj/)
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in
//! all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
//! THE SOFTWARE.
//!
//! ## Markdown
//!
//! Copyright © 2004, John Gruber
//! http://daringfireball.net/
//! All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:
//!
//! * Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
//! * Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
//! * Neither the name “Markdown” nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.
//!
//! This software is provided by the copyright holders and contributors “as is” and any express or implied warranties, including, but not limited to, the implied warranties of merchantability and fitness for a particular purpose are disclaimed. In no event shall the copyright owner or contributors be liable for any direct, indirect, incidental, special, exemplary, or consequential damages (including, but not limited to, procurement of substitute goods or services; loss of use, data, or profits; or business interruption) however caused and on any theory of liability, whether in contract, strict liability, or tort (including negligence or otherwise) arising in any way out of the use of this software, even if advised of the possibility of such damage.

use std::collections::HashMap;

use super::helpers::{
    advance, exec, expand_tabs, first_line, prefix, replace_all, rtrim, search, skip_chars,
    split_cells, substring, test, trim, trim_end, trim_trailing_blank_lines,
};
use super::latex_ext;
use super::rules;
use super::token::{Kind, TokId, Token};

#[derive(Clone, Copy, Debug)]
pub(super) struct State {
    pub in_link: bool,
    pub in_raw_block: bool,
    pub link_emitted: bool,
    pub top: bool,
}

#[derive(Clone, Debug)]
pub(super) struct LinkDef {
    pub href: String,
    pub title: String,
}

pub(super) struct Lexer {
    pub arena: Vec<Token>,
    pub links: HashMap<String, LinkDef>,
    pub inline_queue: Vec<(String, TokId)>,
    pub state: State,
}

pub(super) struct Lexed {
    pub arena: Vec<Token>,
    pub tokens: Vec<TokId>,
    pub has_links: bool,
}

pub(super) fn lex(src: &str) -> Lexed {
    let mut lexer = Lexer {
        arena: Vec::new(),
        links: HashMap::new(),
        inline_queue: Vec::new(),
        state: State {
            in_link: false,
            in_raw_block: false,
            link_emitted: false,
            top: true,
        },
    };
    let src = rules::carriage_return().replace_all(src, "\n");
    let mut tokens = Vec::new();
    lexer.block_tokens(&src, &mut tokens, false);
    let mut index = 0;
    while index < lexer.inline_queue.len() {
        let (inline_src, target) = lexer.inline_queue[index].clone();
        let mut children = std::mem::take(&mut lexer.arena[target].tokens);
        lexer.inline_tokens(&inline_src, &mut children);
        lexer.arena[target].tokens = children;
        index += 1;
    }
    lexer.inline_queue.clear();
    let has_links = !lexer.links.is_empty();
    Lexed {
        arena: lexer.arena,
        tokens,
        has_links,
    }
}

fn indent_code_compensation(raw: &str, text: &str) -> String {
    let Some(found) = exec(rules::indent_code_compensation(), raw) else {
        return text.to_owned();
    };
    let indent_to_code = found.str(1).chars().count();
    text.split('\n')
        .map(|node| match exec(rules::beginning_space(), node) {
            None => node.to_owned(),
            Some(space) => {
                if space.whole().chars().count() >= indent_to_code {
                    skip_chars(node, indent_to_code).to_owned()
                } else {
                    node.to_owned()
                }
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Lexer {
    pub(super) fn push(&mut self, token: Token) -> TokId {
        self.arena.push(token);
        self.arena.len() - 1
    }

    fn push_inline(&mut self, token: Token, src: &str) -> TokId {
        let id = self.push(token);
        self.inline_queue.push((src.to_owned(), id));
        id
    }

    pub(super) fn any_punctuation_unescape(&self, text: &str) -> String {
        replace_all(rules::inline_any_punctuation(), text, |found| {
            found.str(1).to_owned()
        })
    }

    pub(super) fn block_tokens(
        &mut self,
        src: &str,
        tokens: &mut Vec<TokId>,
        last_paragraph_clipped: bool,
    ) {
        let mut last_paragraph_clipped = last_paragraph_clipped;
        let mut src = src;
        while !src.is_empty() {
            if let Some(token) = latex_ext::tokenize_block_latex(src) {
                src = advance(src, token.raw.len());
                let id = self.push(token);
                tokens.push(id);
                continue;
            }

            if let Some(found) = exec(rules::block_newline(), src)
                && !found.whole().is_empty()
            {
                let raw = found.whole();
                src = advance(src, raw.len());
                if raw.len() == 1 && !tokens.is_empty() {
                    let last = tokens[tokens.len() - 1];
                    self.arena[last].raw.push('\n');
                } else {
                    let id = self.push(Token::new(Kind::Space, raw));
                    tokens.push(id);
                }
                continue;
            }

            if let Some(token) = self.code(src) {
                src = advance(src, self.arena[token].raw.len());
                let last = tokens.last().copied();
                if let Some(last) = last
                    .filter(|last| matches!(self.arena[*last].kind, Kind::Paragraph | Kind::Text))
                {
                    let (raw, text) = (
                        self.arena[token].raw.clone(),
                        self.arena[token].text.clone(),
                    );
                    let last_token = &mut self.arena[last];
                    if !last_token.raw.ends_with('\n') {
                        last_token.raw.push('\n');
                    }
                    last_token.raw.push_str(&raw);
                    last_token.text.push('\n');
                    last_token.text.push_str(&text);
                    let merged = last_token.text.clone();
                    if let Some(entry) = self.inline_queue.last_mut() {
                        entry.0 = merged;
                    }
                } else {
                    tokens.push(token);
                }
                continue;
            }

            if let Some(token) = self.fences(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            if let Some(token) = self.heading(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            if let Some(token) = self.hr(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            if let Some(token) = self.blockquote(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            if let Some(token) = self.list(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            if let Some(token) = self.html(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            if let Some(token) = self.def(src) {
                src = advance(src, self.arena[token].raw.len());
                let last = tokens.last().copied();
                if let Some(last) = last
                    .filter(|last| matches!(self.arena[*last].kind, Kind::Paragraph | Kind::Text))
                {
                    let raw = self.arena[token].raw.clone();
                    let last_token = &mut self.arena[last];
                    if !last_token.raw.ends_with('\n') {
                        last_token.raw.push('\n');
                    }
                    last_token.raw.push_str(&raw);
                    last_token.text.push('\n');
                    last_token.text.push_str(&raw);
                    let merged = last_token.text.clone();
                    if let Some(entry) = self.inline_queue.last_mut() {
                        entry.0 = merged;
                    }
                } else {
                    let tag = self.arena[token].tag.clone();
                    if !self.links.contains_key(&tag) {
                        self.links.insert(
                            tag,
                            LinkDef {
                                href: self.arena[token].href.clone(),
                                title: self.arena[token].title.clone(),
                            },
                        );
                        tokens.push(token);
                    }
                }
                continue;
            }

            if let Some(token) = self.table(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            if let Some(token) = self.lheading(src) {
                src = advance(src, self.arena[token].raw.len());
                tokens.push(token);
                continue;
            }

            let mut cut_src = src;
            let first_len = src.chars().next().map_or(0, char::len_utf8);
            if let Some(start_index) = latex_ext::start_block(&src[first_len..]) {
                cut_src = prefix(src, first_len + start_index);
            }
            if self.state.top
                && let Some(token) = self.paragraph(cut_src)
            {
                let last = tokens.last().copied();
                if let Some(last) = last.filter(|last| {
                    last_paragraph_clipped && self.arena[*last].kind == Kind::Paragraph
                }) {
                    let (raw, text) = (
                        self.arena[token].raw.clone(),
                        self.arena[token].text.clone(),
                    );
                    let last_token = &mut self.arena[last];
                    if !last_token.raw.ends_with('\n') {
                        last_token.raw.push('\n');
                    }
                    last_token.raw.push_str(&raw);
                    last_token.text.push('\n');
                    last_token.text.push_str(&text);
                    let merged = last_token.text.clone();
                    self.inline_queue.pop();
                    if let Some(entry) = self.inline_queue.last_mut() {
                        entry.0 = merged;
                    }
                } else {
                    tokens.push(token);
                }
                last_paragraph_clipped = cut_src.len() != src.len();
                src = advance(src, self.arena[token].raw.len());
                continue;
            }

            if let Some(token) = self.block_text(src) {
                src = advance(src, self.arena[token].raw.len());
                let last = tokens.last().copied();
                if let Some(last) = last.filter(|last| self.arena[*last].kind == Kind::Text) {
                    let (raw, text) = (
                        self.arena[token].raw.clone(),
                        self.arena[token].text.clone(),
                    );
                    let last_token = &mut self.arena[last];
                    if !last_token.raw.ends_with('\n') {
                        last_token.raw.push('\n');
                    }
                    last_token.raw.push_str(&raw);
                    last_token.text.push('\n');
                    last_token.text.push_str(&text);
                    let merged = last_token.text.clone();
                    self.inline_queue.pop();
                    if let Some(entry) = self.inline_queue.last_mut() {
                        entry.0 = merged;
                    }
                } else {
                    tokens.push(token);
                }
                continue;
            }

            break;
        }
        self.state.top = true;
    }

    fn code(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_code(), src)?;
        let raw = trim_trailing_blank_lines(found.whole());
        let text = rules::code_remove_indent().replace_all(&raw, "");
        Some(self.push(Token::with_text(Kind::Code, raw, text)))
    }

    fn fences(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_fences(), src)?;
        let raw = found.whole();
        let text = indent_code_compensation(raw, found.str(3));
        let lang = if found.str(2).is_empty() {
            String::new()
        } else {
            self.any_punctuation_unescape(trim(found.str(2)))
        };
        let mut token = Token::with_text(Kind::Code, raw, text);
        token.lang = Some(lang);
        Some(self.push(token))
    }

    fn heading(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_heading(), src)?;
        let mut text = trim(found.str(2)).to_owned();
        if test(rules::ending_hash(), &text) {
            let trimmed = rtrim(&text, '#').to_owned();
            if trimmed.is_empty() || test(rules::ending_space_char(), &trimmed) {
                text = trim(&trimmed).to_owned();
            }
        }
        let mut token = Token::with_text(Kind::Heading, rtrim(found.whole(), '\n'), text.clone());
        token.depth = found.str(1).len();
        Some(self.push_inline(token, &text))
    }

    fn hr(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_hr(), src)?;
        Some(self.push(Token::new(Kind::Hr, rtrim(found.whole(), '\n'))))
    }

    fn blockquote(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_blockquote(), src)?;
        let mut lines: Vec<String> = rtrim(found.whole(), '\n')
            .split('\n')
            .map(str::to_owned)
            .collect();
        let mut raw = String::new();
        let mut text = String::new();
        let mut tokens: Vec<TokId> = Vec::new();

        while !lines.is_empty() {
            let mut in_blockquote = false;
            let mut current_lines: Vec<&str> = Vec::new();
            let mut index = 0;
            while index < lines.len() {
                if test(rules::blockquote_start(), &lines[index]) {
                    current_lines.push(&lines[index]);
                    in_blockquote = true;
                } else if !in_blockquote {
                    current_lines.push(&lines[index]);
                } else {
                    break;
                }
                index += 1;
            }
            let current_raw = current_lines.join("\n");
            lines.drain(..index);

            let setext = replace_all(rules::blockquote_setext_replace(), &current_raw, |found| {
                format!("\n    {}", found.str(1))
            });
            let current_text = rules::blockquote_setext_replace2().replace_all(&setext, "");
            raw = if raw.is_empty() {
                current_raw
            } else {
                format!("{raw}\n{current_raw}")
            };
            text = if text.is_empty() {
                current_text.clone()
            } else {
                format!("{text}\n{current_text}")
            };

            let top = self.state.top;
            self.state.top = true;
            self.block_tokens(&current_text, &mut tokens, true);
            self.state.top = top;

            if lines.is_empty() {
                break;
            }

            let Some(last) = tokens.last().copied() else {
                continue;
            };
            match self.arena[last].kind {
                Kind::Code => break,
                Kind::Blockquote => {
                    let old_raw = self.arena[last].raw.clone();
                    let old_text = self.arena[last].text.clone();
                    let continuation = lines.join("\n");
                    let new_text = format!(
                        "{old_raw}\n{}",
                        rules::blockquote_setext_replace2().replace_all(&continuation, "")
                    );
                    let Some(new_token) = self.blockquote(&new_text) else {
                        break;
                    };
                    let last_index = tokens.len() - 1;
                    tokens[last_index] = new_token;
                    raw = format!("{raw}\n{continuation}");
                    let kept = prefix(&text, text.len().saturating_sub(old_text.len())).to_owned();
                    text = kept + &self.arena[new_token].text;
                    break;
                }
                Kind::List => {
                    let old_raw = self.arena[last].raw.clone();
                    let new_text = format!("{old_raw}\n{}", lines.join("\n"));
                    let Some(new_token) = self.list(&new_text) else {
                        break;
                    };
                    let last_index = tokens.len() - 1;
                    tokens[last_index] = new_token;
                    let new_raw = self.arena[new_token].raw.clone();
                    raw =
                        prefix(&raw, raw.len().saturating_sub(old_raw.len())).to_owned() + &new_raw;
                    text = prefix(&text, text.len().saturating_sub(old_raw.len())).to_owned()
                        + &new_raw;
                    lines = advance(&new_text, new_raw.len())
                        .split('\n')
                        .map(str::to_owned)
                        .collect();
                    continue;
                }
                _ => {}
            }
        }

        let mut token = Token::with_text(Kind::Blockquote, raw, text);
        token.tokens = tokens;
        Some(self.push(token))
    }

    fn list(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_list(), src)?;
        let bull = trim(found.str(1)).to_owned();
        let ordered = bull.len() > 1;
        let mut list = Token::new(Kind::List, "");
        list.ordered = ordered;
        list.start = if ordered {
            bull[..bull.len() - 1].parse().unwrap_or(0)
        } else {
            0
        };
        let bull_pattern = if ordered {
            format!("\\d{{1,9}}\\{}", &bull[bull.len() - 1..])
        } else {
            format!("\\{bull}")
        };

        let item_regex = rules::list_item_regex(&bull_pattern);
        let mut ends_with_blank_line = false;
        let mut src = src;
        let mut items: Vec<TokId> = Vec::new();
        while !src.is_empty() {
            let mut end_early = false;
            let Some(cap) = exec(&item_regex, src) else {
                break;
            };
            if test(rules::block_hr(), src) {
                break;
            }

            let mut raw = cap.whole().to_owned();
            src = advance(src, raw.len());

            let prefix_len = cap.str(1).len();
            let mut line = expand_tabs(first_line(cap.str(2)), prefix_len);
            let mut next_line = first_line(src).to_owned();
            let mut blank_line = trim(&line).is_empty();

            let mut item_contents = String::new();
            let indent: usize;
            if blank_line {
                indent = prefix_len + 1;
            } else {
                let mut spaces = search(rules::non_space_char(), &line).unwrap_or(0);
                if spaces > 4 {
                    spaces = 1;
                }
                item_contents = skip_chars(&line, spaces).to_owned();
                indent = spaces + prefix_len;
            }

            if blank_line && test(rules::blank_line(), &next_line) {
                raw.push_str(&next_line);
                raw.push('\n');
                src = advance(src, next_line.len() + 1);
                end_early = true;
            }

            if !end_early {
                let next_bullet_regex = rules::next_bullet_regex(indent);
                let hr_regex = rules::hr_regex(indent);
                let fences_begin_regex = rules::fences_begin_regex(indent);
                let heading_begin_regex = rules::heading_begin_regex(indent);
                let html_begin_regex = rules::html_begin_regex(indent);
                let blockquote_begin_regex = rules::blockquote_begin_regex(indent);

                while !src.is_empty() {
                    let raw_line = first_line(src);
                    next_line = raw_line.to_owned();
                    let next_line_without_tabs = next_line.replace('\t', "    ");

                    if test(fences_begin_regex, &next_line) {
                        break;
                    }
                    if test(heading_begin_regex, &next_line) {
                        break;
                    }
                    if test(html_begin_regex, &next_line) {
                        break;
                    }
                    if test(blockquote_begin_regex, &next_line) {
                        break;
                    }
                    if test(next_bullet_regex, &next_line) {
                        break;
                    }
                    if test(hr_regex, &next_line) {
                        break;
                    }

                    let first_non_space = search(rules::non_space_char(), &next_line_without_tabs)
                        .map_or(-1, |index| index as isize);
                    if first_non_space >= indent as isize || trim(&next_line).is_empty() {
                        item_contents.push('\n');
                        item_contents.push_str(skip_chars(&next_line_without_tabs, indent));
                    } else {
                        if blank_line {
                            break;
                        }
                        let line_indent =
                            search(rules::non_space_char(), &line.replace('\t', "    "))
                                .map_or(-1, |index| index as isize);
                        if line_indent >= 4 {
                            break;
                        }
                        if test(fences_begin_regex, &line) {
                            break;
                        }
                        if test(heading_begin_regex, &line) {
                            break;
                        }
                        if test(hr_regex, &line) {
                            break;
                        }
                        item_contents.push('\n');
                        item_contents.push_str(&next_line);
                    }

                    blank_line = trim(&next_line).is_empty();
                    raw.push_str(raw_line);
                    raw.push('\n');
                    let consumed = raw_line.len() + 1;
                    line = skip_chars(&next_line_without_tabs, indent).to_owned();
                    src = advance(src, consumed);
                }
            }

            if !list.loose {
                if ends_with_blank_line {
                    list.loose = true;
                } else if test(rules::double_blank_line(), &raw) {
                    ends_with_blank_line = true;
                }
            }

            let mut item = Token::with_text(Kind::ListItem, raw.clone(), item_contents.clone());
            item.task = test(rules::list_is_task(), &item_contents);
            items.push(self.push(item));
            list.raw.push_str(&raw);
        }

        let last_item = *items.last()?;
        let trimmed_raw = trim_end(&self.arena[last_item].raw).to_owned();
        let trimmed_text = trim_end(&self.arena[last_item].text).to_owned();
        self.arena[last_item].raw = trimmed_raw;
        self.arena[last_item].text = trimmed_text;
        list.raw = trim_end(&list.raw).to_owned();

        for item in &items {
            self.state.top = false;
            let item_text = self.arena[*item].text.clone();
            let mut item_tokens = Vec::new();
            self.block_tokens(&item_text, &mut item_tokens, false);
            self.arena[*item].tokens = item_tokens.clone();

            if !list.loose {
                let has_multiple_line_breaks = item_tokens.iter().any(|token| {
                    self.arena[*token].kind == Kind::Space
                        && test(rules::any_line(), &self.arena[*token].raw)
                });
                list.loose = has_multiple_line_breaks;
            }
        }

        for item in &items {
            let first = self.arena[*item].tokens.first().copied();
            let is_text_like = first.is_some_and(|token| {
                matches!(self.arena[token].kind, Kind::Text | Kind::Paragraph)
            });
            if self.arena[*item].task && is_text_like {
                let first = first.unwrap_or_default();
                let replace_task = |value: &str| rules::list_replace_task().replace(value, "");
                self.arena[*item].text = replace_task(&self.arena[*item].text);
                self.arena[first].raw = replace_task(&self.arena[first].raw);
                self.arena[first].text = replace_task(&self.arena[first].text);
                for index in (0..self.inline_queue.len()).rev() {
                    if test(rules::list_is_task(), &self.inline_queue[index].0) {
                        let replaced = replace_task(&self.inline_queue[index].0);
                        self.inline_queue[index].0 = replaced;
                        break;
                    }
                }

                let item_raw = self.arena[*item].raw.clone();
                if let Some(task_raw) = exec(rules::list_task_checkbox(), &item_raw) {
                    let mut checkbox = Token::new(Kind::Checkbox, format!("{} ", task_raw.whole()));
                    checkbox.checked = task_raw.whole() != "[ ]";
                    self.arena[*item].checked = checkbox.checked;
                    if list.loose {
                        let checkbox_raw = checkbox.raw.clone();
                        let checkbox_id = self.push(checkbox);
                        self.arena[first].raw = format!("{checkbox_raw}{}", self.arena[first].raw);
                        self.arena[first].text =
                            format!("{checkbox_raw}{}", self.arena[first].text);
                        self.arena[first].tokens.insert(0, checkbox_id);
                    } else {
                        let checkbox_id = self.push(checkbox);
                        self.arena[*item].tokens.insert(0, checkbox_id);
                    }
                }
            } else if self.arena[*item].task {
                self.arena[*item].task = false;
            }
        }

        if list.loose {
            for item in &items {
                self.arena[*item].loose = true;
                let children = self.arena[*item].tokens.clone();
                for child in children {
                    if self.arena[child].kind == Kind::Text {
                        self.arena[child].kind = Kind::Paragraph;
                    }
                }
            }
        }

        list.items = items;
        Some(self.push(list))
    }

    fn html(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_html(), src)?;
        let raw = trim_trailing_blank_lines(found.whole());
        let mut token = Token::with_text(Kind::Html, raw.clone(), raw);
        token.block = true;
        Some(self.push(token))
    }

    fn def(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_def(), src)?;
        let tag = rules::multiple_space().replace_all(&found.str(1).to_lowercase(), " ");
        let href = if found.has(2) {
            let unbracketed = replace_all(rules::href_brackets(), found.str(2), |inner| {
                inner.str(1).to_owned()
            });
            self.any_punctuation_unescape(&unbracketed)
        } else {
            String::new()
        };
        let title = match found.get(3) {
            Some(title) if !title.is_empty() => {
                self.any_punctuation_unescape(substring(title, 1, title.len() - 1))
            }
            _ => String::new(),
        };
        let mut token = Token::new(Kind::Def, rtrim(found.whole(), '\n'));
        token.tag = tag;
        token.href = href;
        token.title = title;
        Some(self.push(token))
    }

    fn table(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_table(), src)?;
        if !test(rules::table_delimiter(), found.str(2)) {
            return None;
        }
        let headers = split_cells(found.str(1), None);
        let aligns_source = rules::table_align_chars().replace_all(found.str(2), "");
        let align_count = aligns_source.split('|').count();
        let rows: Vec<String> = if !trim(found.str(3)).is_empty() {
            rules::table_row_blank_line()
                .replace_all(found.str(3), "")
                .split('\n')
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };

        let mut item = Token::new(Kind::Table, rtrim(found.whole(), '\n'));
        if headers.len() != align_count {
            return None;
        }

        for header in &headers {
            let cell = Token::with_text(Kind::TableCell, "", header.clone());
            let id = self.push_inline(cell, header);
            item.header.push(id);
        }

        for row in &rows {
            let mut cells = Vec::new();
            for cell_text in split_cells(row, Some(item.header.len())) {
                let cell = Token::with_text(Kind::TableCell, "", cell_text.clone());
                cells.push(self.push_inline(cell, &cell_text));
            }
            item.rows.push(cells);
        }

        Some(self.push(item))
    }

    fn lheading(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_lheading(), src)?;
        let text = trim(found.str(1)).to_owned();
        let mut token = Token::with_text(Kind::Heading, rtrim(found.whole(), '\n'), text.clone());
        token.depth = if found.str(2).starts_with('=') { 1 } else { 2 };
        Some(self.push_inline(token, &text))
    }

    fn paragraph(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_paragraph(), src)?;
        let captured = found.str(1);
        let text = captured.strip_suffix('\n').unwrap_or(captured).to_owned();
        let token = Token::with_text(Kind::Paragraph, found.whole(), text.clone());
        Some(self.push_inline(token, &text))
    }

    fn block_text(&mut self, src: &str) -> Option<TokId> {
        let found = exec(rules::block_text(), src)?;
        let text = found.whole().to_owned();
        let token = Token::with_text(Kind::Text, text.clone(), text.clone());
        Some(self.push_inline(token, &text))
    }
}
