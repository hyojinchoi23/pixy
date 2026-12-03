//! `StdinBuffer` buffers input and emits complete sequences.
//!
//! Stdin chunks can split escape sequences such as mouse events, so partial sequences are held
//! until they complete. Time is passed in by the caller: [`StdinBuffer::process`] schedules a
//! deadline and [`StdinBuffer::poll`] flushes the buffer once the deadline has passed.
//!
//! Based on code from OpenTUI (<https://github.com/anomalyco/opentui>)
//! MIT License - Copyright (c) 2025 opentui

use crate::js;

const ESC: char = '\x1b';
const DEFAULT_SEQUENCE_TIMEOUT_MS: f64 = 50.0;
const DEFAULT_ESCAPE_TIMEOUT_MS: f64 = 10.0;
const BRACKETED_PASTE_START: &str = "\x1b[200~";
const BRACKETED_PASTE_END: &str = "\x1b[201~";
const TERMINAL_REPLY_HEADER_PATTERN: &str =
    r"^\x1b(?:\](?:1[01];|4;\d{1,3};|7501;\?)|P>\||_G(?:[a-z]=\d+,)*[a-z]=\d+;)";

fn is_terminal_reply_header(data: &str) -> bool {
    js::regex!(TERMINAL_REPLY_HEADER_PATTERN, "")
        .find(data)
        .is_some()
}

fn is_control_string(data: &[char]) -> bool {
    matches!(data, [ESC, ']' | 'P' | '_', ..])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SequenceStatus {
    Complete,
    Incomplete,
    NotEscape,
}

fn complete_if(condition: bool) -> SequenceStatus {
    if condition {
        SequenceStatus::Complete
    } else {
        SequenceStatus::Incomplete
    }
}

fn is_complete_sequence(data: &[char]) -> SequenceStatus {
    if data.first() != Some(&ESC) {
        return SequenceStatus::NotEscape;
    }
    if data.len() == 1 {
        return SequenceStatus::Incomplete;
    }
    match data[1] {
        '[' => {
            if data.get(2) == Some(&'M') {
                return complete_if(data.len() >= 6);
            }
            is_complete_csi_sequence(data)
        }
        ']' => complete_if(ends_with_string_terminator(data, true)),
        'P' | '_' => complete_if(ends_with_string_terminator(data, false)),
        'O' => complete_if(data.len() >= 3),
        _ => SequenceStatus::Complete,
    }
}

fn ends_with_string_terminator(data: &[char], allow_bel: bool) -> bool {
    data.ends_with(&[ESC, '\\']) || (allow_bel && data.last() == Some(&'\x07'))
}

fn is_ascii_digits(chars: &[char]) -> bool {
    !chars.is_empty() && chars.iter().all(char::is_ascii_digit)
}

fn is_complete_csi_sequence(data: &[char]) -> SequenceStatus {
    if data.len() < 3 {
        return SequenceStatus::Incomplete;
    }
    let payload = &data[2..];
    let Some(&last) = payload.last() else {
        return SequenceStatus::Incomplete;
    };
    if !('\u{40}'..='\u{7e}').contains(&last) {
        return SequenceStatus::Incomplete;
    }
    if payload.first() == Some(&'<') {
        if matches!(last, 'M' | 'm') {
            let parts: Vec<&[char]> = payload[1..payload.len() - 1]
                .split(|ch| *ch == ';')
                .collect();
            if parts.len() == 3 && parts.iter().all(|part| is_ascii_digits(part)) {
                return SequenceStatus::Complete;
            }
        }
        return SequenceStatus::Incomplete;
    }
    SequenceStatus::Complete
}

fn parse_unmodified_kitty_printable_codepoint(sequence: &str) -> Option<u64> {
    let body = sequence.strip_prefix("\x1b[")?.strip_suffix('u')?;
    let parts: Vec<&str> = body.split(':').collect();
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let valid = match parts.as_slice() {
        [first] => !first.is_empty() && digits(first),
        [first, second] => !first.is_empty() && digits(first) && digits(second),
        [first, second, third] => {
            !first.is_empty()
                && digits(first)
                && digits(second)
                && !third.is_empty()
                && digits(third)
        }
        _ => false,
    };
    if !valid {
        return None;
    }
    let codepoint = parts[0].parse::<u64>().unwrap_or(u64::MAX);
    (codepoint >= 32).then_some(codepoint)
}

fn extract_complete_sequences(buffer: &str) -> (Vec<String>, String) {
    let chars: Vec<char> = buffer.chars().collect();
    let mut sequences = Vec::new();
    let mut pos = 0;

    while pos < chars.len() {
        let remaining = &chars[pos..];
        if remaining[0] != ESC {
            sequences.push(remaining[0].to_string());
            pos += 1;
            continue;
        }

        let terminal_reply = is_control_string(remaining)
            && is_terminal_reply_header(&remaining.iter().collect::<String>());
        let mut seq_end = 1;
        while seq_end <= remaining.len() {
            if terminal_reply && seq_end > 2 {
                let ch = remaining[seq_end - 1];
                if ch == '\x18' || ch == '\x1a' {
                    pos += seq_end;
                    break;
                }
                if ch == ESC && seq_end < remaining.len() && remaining[seq_end] != '\\' {
                    pos += seq_end - 1;
                    break;
                }
            }
            let candidate = &remaining[..seq_end];
            match is_complete_sequence(candidate) {
                SequenceStatus::Complete => {
                    if candidate == [ESC, ESC]
                        && matches!(remaining.get(seq_end), Some('[' | ']' | 'O' | 'P' | '_'))
                    {
                        sequences.push(ESC.to_string());
                        pos += 1;
                        break;
                    }
                    sequences.push(candidate.iter().collect());
                    pos += seq_end;
                    break;
                }
                SequenceStatus::Incomplete => seq_end += 1,
                SequenceStatus::NotEscape => {
                    sequences.push(candidate.iter().collect());
                    pos += seq_end;
                    break;
                }
            }
        }

        if seq_end > remaining.len() {
            return (sequences, remaining.iter().collect());
        }
    }

    (sequences, String::new())
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StdinBufferOptions {
    pub timeout: Option<f64>,
    pub escape_timeout: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StdinEvent {
    Data(String),
    Paste(String),
}

#[derive(Clone, Debug)]
pub struct StdinBuffer {
    buffer: String,
    deadline: Option<f64>,
    timeout_ms: f64,
    escape_timeout_ms: f64,
    paste_mode: bool,
    paste_buffer: String,
    paste_tail: String,
    pending_kitty_printable_codepoint: Option<u64>,
}

impl Default for StdinBuffer {
    fn default() -> Self {
        Self::new(StdinBufferOptions::default())
    }
}

fn last_chars(text: &str, count: usize) -> &str {
    match text.char_indices().rev().nth(count.saturating_sub(1)) {
        Some((index, _)) => &text[index..],
        None => text,
    }
}

impl StdinBuffer {
    pub fn new(options: StdinBufferOptions) -> Self {
        Self {
            buffer: String::new(),
            deadline: None,
            timeout_ms: options.timeout.unwrap_or(DEFAULT_SEQUENCE_TIMEOUT_MS),
            escape_timeout_ms: options.escape_timeout.unwrap_or(DEFAULT_ESCAPE_TIMEOUT_MS),
            paste_mode: false,
            paste_buffer: String::new(),
            paste_tail: String::new(),
            pending_kitty_printable_codepoint: None,
        }
    }

    pub fn deadline(&self) -> Option<f64> {
        self.deadline
    }

    pub fn process_bytes(&mut self, data: &[u8], now: f64) -> Vec<StdinEvent> {
        match data {
            [byte] if *byte > 127 => {
                let converted = format!("\x1b{}", char::from(*byte - 128));
                self.process(&converted, now)
            }
            _ => self.process(&String::from_utf8_lossy(data), now),
        }
    }

    pub fn process(&mut self, data: &str, now: f64) -> Vec<StdinEvent> {
        let mut events = Vec::new();
        self.process_into(data, now, &mut events);
        events
    }

    pub fn poll(&mut self, now: f64) -> Vec<StdinEvent> {
        let mut events = Vec::new();
        while let Some(deadline) = self.deadline.filter(|deadline| *deadline <= now) {
            self.deadline = None;
            for sequence in self.flush() {
                let chars: Vec<char> = sequence.chars().collect();
                if chars.len() > 2 && is_control_string(&chars) {
                    let head: String = chars[..2].iter().collect();
                    let tail: String = chars[2..].iter().collect();
                    self.emit_data_sequence(&head, &mut events);
                    self.process_into(&tail, deadline, &mut events);
                } else {
                    self.emit_data_sequence(&sequence, &mut events);
                }
            }
        }
        events
    }

    fn finish_paste(&mut self, end_index: usize, now: f64, events: &mut Vec<StdinEvent>) {
        let pasted_content = self.paste_buffer[..end_index].to_string();
        let remaining = self.paste_buffer[end_index + BRACKETED_PASTE_END.len()..].to_string();

        self.paste_mode = false;
        self.paste_buffer.clear();
        self.paste_tail.clear();
        self.pending_kitty_printable_codepoint = None;

        events.push(StdinEvent::Paste(pasted_content));

        if !remaining.is_empty() {
            self.process_into(&remaining, now, events);
        }
    }

    fn process_into(&mut self, data: &str, now: f64, events: &mut Vec<StdinEvent>) {
        self.deadline = None;

        if data.is_empty() && self.buffer.is_empty() {
            self.emit_data_sequence("", events);
            return;
        }

        self.buffer.push_str(data);

        if self.paste_mode {
            let searched = format!("{}{}", self.paste_tail, self.buffer);
            let end_index = searched
                .find(BRACKETED_PASTE_END)
                .map(|found| self.paste_buffer.len() - self.paste_tail.len() + found);
            self.paste_buffer.push_str(&self.buffer);
            self.paste_tail = last_chars(&searched, BRACKETED_PASTE_END.len() - 1).to_string();
            self.buffer.clear();

            if let Some(end_index) = end_index {
                self.finish_paste(end_index, now, events);
            }
            return;
        }

        if let Some(start_index) = self.buffer.find(BRACKETED_PASTE_START) {
            if start_index > 0 {
                let before_paste = self.buffer[..start_index].to_string();
                let (sequences, _) = extract_complete_sequences(&before_paste);
                for sequence in sequences {
                    self.emit_data_sequence(&sequence, events);
                }
            }

            self.pending_kitty_printable_codepoint = None;
            self.paste_buffer =
                self.buffer[start_index + BRACKETED_PASTE_START.len()..].to_string();
            self.paste_mode = true;
            self.paste_tail =
                last_chars(&self.paste_buffer, BRACKETED_PASTE_END.len() - 1).to_string();
            self.buffer.clear();

            if let Some(end_index) = self.paste_buffer.find(BRACKETED_PASTE_END) {
                self.finish_paste(end_index, now, events);
            }
            return;
        }

        let (sequences, remainder) = extract_complete_sequences(&self.buffer);
        self.buffer = remainder;

        for sequence in sequences {
            self.emit_data_sequence(&sequence, events);
        }

        if !self.buffer.is_empty() {
            if is_terminal_reply_header(&self.buffer) {
                return;
            }
            let timeout = if self.buffer == "\x1b" {
                self.escape_timeout_ms
            } else {
                self.timeout_ms
            };
            self.deadline = Some(now + timeout);
        }
    }

    fn emit_data_sequence(&mut self, sequence: &str, events: &mut Vec<StdinEvent>) {
        let mut chars = sequence.chars();
        let raw_codepoint = match (chars.next(), chars.next()) {
            (Some(ch), None) if ch.len_utf16() == 1 => Some(u64::from(u32::from(ch))),
            _ => None,
        };
        if raw_codepoint.is_some() && raw_codepoint == self.pending_kitty_printable_codepoint {
            self.pending_kitty_printable_codepoint = None;
            return;
        }

        self.pending_kitty_printable_codepoint =
            parse_unmodified_kitty_printable_codepoint(sequence);
        events.push(StdinEvent::Data(sequence.to_string()));
    }

    pub fn flush(&mut self) -> Vec<String> {
        self.deadline = None;

        if self.buffer.is_empty() {
            return Vec::new();
        }

        let sequences = vec![std::mem::take(&mut self.buffer)];
        self.pending_kitty_printable_codepoint = None;
        sequences
    }

    pub fn clear(&mut self) {
        self.deadline = None;
        self.buffer.clear();
        self.paste_mode = false;
        self.paste_buffer.clear();
        self.paste_tail.clear();
        self.pending_kitty_printable_codepoint = None;
    }

    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    pub fn destroy(&mut self) {
        self.clear();
    }
}
