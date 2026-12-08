use std::{io, path::PathBuf};

use bytes::Bytes;
use encoding_rs::{Decoder, Encoding};
use futures::{StreamExt, TryStreamExt, stream};
use pixy_identity::TEMP_OUTPUT_PREFIX;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt};
use tokio_util::io::{ReaderStream, StreamReader};

use super::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, TruncationOptions, TruncationResult,
    truncate_tail,
};
use crate::utils::{
    ansi::{split_incomplete_ansi_suffix, strip_ansi},
    output_files::{
        OutputFileResult, OutputFileStream, OutputFileSystem, create_output_file_stream,
    },
    shell::sanitize_binary_output,
    text::trim_js,
};

#[derive(Clone, Debug, Default)]
pub struct OutputAccumulatorOptions {
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
    pub temp_file_prefix: Option<String>,
    pub fallback_encoding: Option<&'static Encoding>,
}

#[derive(Clone, Debug)]
pub struct OutputSnapshot {
    pub content: String,
    pub truncation: TruncationResult,
    /// Set once the full output goes to a file. While output streams in, `Saved` means the file is being written.
    pub full_output_file: Option<OutputFileResult>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FullOutput {
    pub content: String,
    /// Whether `content` omits part of the output.
    pub truncated: bool,
}

/// Where the complete output can be read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FullOutputSource {
    Memory(String),
    File {
        path: PathBuf,
        encoding: Option<&'static Encoding>,
    },
    /// The temp file could not be saved: only the end of the output is left.
    Retained(String),
}

/// A streaming UTF-8 decoder with the replacement and BOM rules of `TextDecoder`.
#[derive(Clone, Debug, Default)]
pub struct Utf8StreamDecoder {
    pending: Vec<u8>,
    started: bool,
    pending_ansi: String,
    decoded_characters: usize,
    invalid_characters: usize,
    removed_bytes: usize,
}

impl Utf8StreamDecoder {
    /// Decode `data`. With `stream` set an incomplete trailing sequence is held back for the next call;
    /// otherwise it becomes a replacement character.
    pub fn decode(&mut self, data: &[u8], stream: bool) -> String {
        let mut buffer = std::mem::take(&mut self.pending);
        buffer.extend_from_slice(data);
        let mut out = String::with_capacity(buffer.len());
        let mut position = 0;
        while position < buffer.len() {
            match std::str::from_utf8(&buffer[position..]) {
                Ok(valid) => {
                    out.push_str(valid);
                    position = buffer.len();
                }
                Err(error) => {
                    let valid_end = position + error.valid_up_to();
                    // INFALLIBLE: `valid_up_to` marks the end of a validated prefix.
                    out.push_str(
                        std::str::from_utf8(&buffer[position..valid_end])
                            .expect("validated UTF-8 prefix"),
                    );
                    position = valid_end;
                    match error.error_len() {
                        Some(length) => {
                            out.push('\u{fffd}');
                            self.invalid_characters += 1;
                            position += length;
                        }
                        None if stream => {
                            self.pending = buffer[position..].to_vec();
                            position = buffer.len();
                        }
                        None => {
                            out.push('\u{fffd}');
                            self.invalid_characters += 1;
                            position = buffer.len();
                        }
                    }
                }
            }
        }
        if !self.started && !out.is_empty() {
            self.started = true;
            if let Some(stripped) = out.strip_prefix('\u{feff}') {
                out = stripped.to_owned();
            }
        }
        out
    }

    pub(crate) fn decode_shell(&mut self, data: &[u8], stream: bool) -> String {
        let decoded = self.decode(data, stream);
        self.decoded_characters += decoded.chars().count();
        let mut text = std::mem::take(&mut self.pending_ansi);
        text.push_str(&decoded);
        if stream && (text.contains('\u{1b}') || text.contains('\u{9b}')) {
            let split = split_incomplete_ansi_suffix(&text);
            self.pending_ansi = split.pending;
            text = split.complete;
        }
        let clean = sanitize_binary_output(&strip_ansi(&text));
        self.removed_bytes += text.len() - clean.len();
        clean
    }
}

/// Decode a complete byte string the way `new TextDecoder().decode(bytes)` does.
pub fn decode_utf8(bytes: &[u8]) -> String {
    Utf8StreamDecoder::default().decode(bytes, false)
}

fn skip_continuation_bytes(bytes: &[u8], mut start: usize) -> usize {
    while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
        start += 1;
    }
    start
}

fn decode_legacy_chunk(decoder: &mut Decoder, bytes: &[u8], last: bool) -> (String, bool) {
    let capacity = decoder
        .max_utf8_buffer_length(bytes.len())
        .expect("decoded chunk size fits in usize");
    let mut text = String::with_capacity(capacity);
    let (_, _, had_errors) = decoder.decode_to_string(bytes, &mut text, last);
    (text, had_errors)
}

pub(super) fn legacy_output_reader(
    reader: impl AsyncRead + Unpin,
    encoding: &'static Encoding,
) -> impl AsyncRead + Unpin {
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let stream = ReaderStream::with_capacity(reader, 64 * 1024)
        .chain(stream::iter([Ok(Bytes::new())]))
        .map_ok(move |bytes| {
            let (text, _) = decode_legacy_chunk(&mut decoder, &bytes, bytes.is_empty());
            Bytes::from(text)
        });
    StreamReader::new(stream)
}

struct FallbackOutput {
    encoding: &'static Encoding,
    decoder: Decoder,
    text: DecodedOutput,
}

/// Incrementally tracks streaming output with bounded memory.
pub struct OutputAccumulator<'a> {
    max_lines: usize,
    max_bytes: usize,
    max_rolling_bytes: usize,
    temp_file_prefix: String,
    file_system: &'a dyn OutputFileSystem,
    temp_dir: PathBuf,
    utf8: DecodedOutput,
    fallback: Option<FallbackOutput>,

    raw_chunks: Vec<Vec<u8>>,
    total_raw_bytes: usize,
    raw_line_start: usize,
    contains_nul: bool,
    finished: bool,

    temp_file: Option<OutputFileStream<'a>>,
    preview_only: bool,
}

impl<'a> OutputAccumulator<'a> {
    pub fn new(
        file_system: &'a dyn OutputFileSystem,
        temp_dir: impl Into<PathBuf>,
        options: OutputAccumulatorOptions,
    ) -> Self {
        let max_bytes = options.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
        Self {
            max_lines: options.max_lines.unwrap_or(DEFAULT_MAX_LINES),
            max_bytes,
            max_rolling_bytes: (max_bytes * 2).max(1),
            temp_file_prefix: options
                .temp_file_prefix
                .unwrap_or_else(|| TEMP_OUTPUT_PREFIX.to_owned()),
            file_system,
            temp_dir: temp_dir.into(),
            utf8: DecodedOutput::new(),
            fallback: options.fallback_encoding.map(|encoding| FallbackOutput {
                encoding,
                decoder: encoding.new_decoder_without_bom_handling(),
                text: DecodedOutput::new(),
            }),
            raw_chunks: Vec::new(),
            total_raw_bytes: 0,
            raw_line_start: 0,
            contains_nul: false,
            finished: false,
            temp_file: None,
            preview_only: false,
        }
    }

    pub fn append(&mut self, data: &[u8]) -> Result<(), String> {
        if self.finished {
            return Err("Cannot append to a finished output accumulator".into());
        }

        if let Some(newline) = data.iter().rposition(|&byte| byte == b'\n') {
            self.raw_line_start = self.total_raw_bytes + newline + 1;
        }
        self.total_raw_bytes += data.len();
        self.contains_nul |= data.contains(&0);
        if self.contains_nul {
            self.fallback = None;
        }
        self.decode(data, true);

        if !self.preview_only {
            if self.temp_file.is_some() || self.should_use_temp_file() {
                self.ensure_temp_file().write(data);
            } else if !data.is_empty() {
                self.raw_chunks.push(data.to_vec());
            }
        }
        Ok(())
    }

    pub(super) fn new_preview(&self) -> Self {
        let mut preview = Self::new(
            self.file_system,
            self.temp_dir.clone(),
            OutputAccumulatorOptions {
                max_lines: Some(self.max_lines),
                max_bytes: Some(self.max_bytes),
                fallback_encoding: self.fallback.as_ref().map(|fallback| fallback.encoding),
                ..Default::default()
            },
        );
        if self.utf8.head_text.is_some() {
            preview.retain_preview_head();
        }
        preview.utf8.decoder = self.utf8.decoder.clone();
        if let (Some(preview), Some(source)) = (&mut preview.fallback, &self.fallback) {
            preview.text.decoder = source.text.decoder.clone();
        }
        preview.preview_only = true;
        preview.reset_preview();
        preview
    }

    pub(super) fn reset_preview(&mut self) {
        self.utf8.reset_preview();
        if let Some(fallback) = &mut self.fallback {
            fallback.text.reset_preview();
        }
        self.total_raw_bytes = 0;
        self.raw_line_start = 0;
        self.contains_nul = false;
    }

    pub(super) fn retain_preview_head(&mut self) {
        self.utf8.head_text = Some(String::new());
        if let Some(fallback) = &mut self.fallback {
            fallback.text.head_text = Some(String::new());
        }
    }

    pub(super) fn retained_preview(&self) -> Option<String> {
        let decoded = self.decoded();
        let head = decoded.head_text.as_ref()?;
        let tail = &decoded.tail_text;
        let overlap = (head.len() + tail.len()).saturating_sub(decoded.total_decoded_bytes);
        Some(format!(
            "{head}{}",
            &tail[skip_continuation_bytes(tail.as_bytes(), overlap)..]
        ))
    }

    pub(super) fn persist(&mut self) {
        self.ensure_temp_file();
    }

    pub(super) fn raw_bytes(&self) -> usize {
        self.total_raw_bytes
    }

    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.decode(&[], false);
        if self.utf8.decoder.invalid_characters == 0 {
            self.fallback = None;
        }
        if !self.preview_only && (self.should_use_temp_file() || self.binary_size().is_some()) {
            self.ensure_temp_file();
        }
    }

    fn decode(&mut self, data: &[u8], stream: bool) {
        self.utf8.decode(data, stream, self.max_rolling_bytes);
        if let Some(fallback) = &mut self.fallback {
            let (text, had_errors) = decode_legacy_chunk(&mut fallback.decoder, data, !stream);
            if had_errors {
                self.fallback = None;
            } else {
                fallback
                    .text
                    .decode(text.as_bytes(), stream, self.max_rolling_bytes);
            }
        }
    }

    fn selected_fallback(&self) -> Option<&FallbackOutput> {
        self.fallback
            .as_ref()
            .filter(|_| self.utf8.decoder.invalid_characters != 0)
    }

    fn decoded(&self) -> &DecodedOutput {
        self.selected_fallback()
            .map_or(&self.utf8, |fallback| &fallback.text)
    }

    pub(super) fn binary_size(&self) -> Option<usize> {
        let decoder = &self.decoded().decoder;
        let invalid = decoder.invalid_characters;
        let decoded = decoder.decoded_characters;
        (self.contains_nul || (invalid > 0 && invalid >= decoded.div_ceil(10)))
            .then_some(self.total_raw_bytes)
    }

    pub(super) fn has_decoded_output(&self) -> bool {
        self.decoded().decoder.decoded_characters != 0
    }

    pub fn snapshot(&mut self, persist_if_truncated: bool) -> OutputSnapshot {
        let tail_truncation = truncate_tail(
            &self.decoded().retained_text(),
            TruncationOptions {
                max_lines: Some(self.max_lines),
                max_bytes: Some(self.max_bytes),
            },
        );
        let total_lines = self.total_lines();
        let total_bytes = self.total_bytes();
        let truncated = total_lines > self.max_lines || total_bytes > self.max_bytes;
        let truncated_by = truncated.then(|| {
            tail_truncation
                .truncated_by
                .unwrap_or(if total_bytes > self.max_bytes {
                    TruncatedBy::Bytes
                } else {
                    TruncatedBy::Lines
                })
        });
        let truncation = TruncationResult {
            truncated,
            truncated_by,
            total_lines,
            total_bytes,
            max_lines: self.max_lines,
            max_bytes: self.max_bytes,
            ..tail_truncation
        };

        if persist_if_truncated && truncation.truncated {
            self.ensure_temp_file();
        }

        OutputSnapshot {
            content: truncation.content.clone(),
            truncation,
            full_output_file: self.output_file_result(),
        }
    }

    /// Flush and close the temp file. Never fails: a failed file shows up as `Failed` in later snapshots.
    pub fn close_temp_file(&mut self) {
        if let Some(file) = self.temp_file.as_mut() {
            file.close();
        }
    }

    /// The complete output, for callers that can take more than the display snapshot. Call after `finish()` and
    /// `close_temp_file()`. Output longer than `max_bytes` raw bytes keeps its first and last `max_bytes / 2`
    /// bytes around an omission marker. When the temp file could not be saved, only the retained tail is left:
    /// up to its last `max_bytes` bytes, behind the same marker when output is missing.
    pub async fn read_full_output(&mut self, max_bytes: usize) -> io::Result<FullOutput> {
        let Some(file) = self.temp_file.as_ref() else {
            return Ok(FullOutput {
                content: self.decoded().tail_text.clone(),
                truncated: false,
            });
        };
        let path = match file.result() {
            OutputFileResult::Failed { .. } => return Ok(self.read_retained_output(max_bytes)),
            OutputFileResult::Saved { path } => path.clone(),
        };
        let mut file = tokio::fs::File::open(&path).await?;
        let size = usize::try_from(file.metadata().await?.len()).unwrap_or(usize::MAX);
        let fallback = self.selected_fallback();
        let decoder = &self.decoded().decoder;
        if fallback.is_some() || decoder.removed_bytes != 0 || decoder.invalid_characters != 0 {
            let total_bytes = self.total_bytes();
            let truncated = total_bytes > max_bytes;
            let head_limit = if truncated { max_bytes / 2 } else { max_bytes };
            let tail_limit = if truncated { max_bytes - head_limit } else { 0 };
            let (head, tail) = match fallback {
                Some(fallback) => {
                    scan_middle(
                        legacy_output_reader(file, fallback.encoding),
                        head_limit,
                        tail_limit,
                        true,
                    )
                    .await?
                }
                None => scan_middle(file, head_limit, tail_limit, true).await?,
            };
            let content = if truncated {
                let omitted = total_bytes.saturating_sub(head.len() + tail.len());
                format!("{head}\n\n[... {omitted} bytes omitted ...]\n\n{tail}")
            } else {
                head
            };
            return Ok(FullOutput { content, truncated });
        }
        if size <= max_bytes {
            let mut bytes = Vec::with_capacity(size);
            file.read_to_end(&mut bytes).await?;
            return Ok(FullOutput {
                content: decode_utf8(&bytes),
                truncated: false,
            });
        }
        let head_bytes = max_bytes / 2;
        let tail_bytes = max_bytes - head_bytes;
        let mut head = vec![0u8; head_bytes];
        let mut tail = vec![0u8; tail_bytes];
        file.read_exact(&mut head).await?;
        file.seek(io::SeekFrom::Start((size - tail_bytes) as u64))
            .await?;
        file.read_exact(&mut tail).await?;
        let head_text = Utf8StreamDecoder::default().decode(&head, true);
        let tail_start = skip_continuation_bytes(&tail, 0);
        let tail_text = decode_utf8(&tail[tail_start..]);
        let omitted = size - head_bytes - tail_bytes;
        Ok(FullOutput {
            content: format!("{head_text}\n\n[... {omitted} bytes omitted ...]\n\n{tail_text}"),
            truncated: true,
        })
    }

    pub fn last_line_bytes(&self) -> usize {
        self.decoded().current_line_bytes
    }

    pub fn total_lines(&self) -> usize {
        self.decoded().total_lines
    }

    pub fn total_bytes(&self) -> usize {
        self.decoded().total_decoded_bytes
    }

    /// Call after `finish()` and `close_temp_file()`.
    pub fn full_output_source(&self) -> FullOutputSource {
        let encoding = self.selected_fallback().map(|fallback| fallback.encoding);
        match self.temp_file.as_ref().map(|file| file.result()) {
            None => {
                let bytes = self.raw_chunks.concat();
                let text = match encoding {
                    Some(encoding) => encoding.decode_without_bom_handling(&bytes).0.into_owned(),
                    None => decode_utf8(&bytes),
                };
                FullOutputSource::Memory(text)
            }
            Some(OutputFileResult::Saved { path }) => FullOutputSource::File {
                path: path.clone(),
                encoding,
            },
            Some(OutputFileResult::Failed { .. }) => self.retained_source(),
        }
    }

    pub(super) fn output_file_result(&self) -> Option<OutputFileResult> {
        self.temp_file.as_ref().map(|file| file.result().clone())
    }

    pub(super) fn task_source(&self, file: Option<OutputFileResult>) -> FullOutputSource {
        match file {
            Some(OutputFileResult::Saved { path }) => FullOutputSource::File {
                path,
                encoding: self.selected_fallback().map(|fallback| fallback.encoding),
            },
            _ => self.retained_source(),
        }
    }

    pub(super) fn match_position(&self) -> OutputMatchPosition {
        let start = |output: &DecodedOutput| {
            if self.finished {
                output.total_decoded_bytes
            } else {
                output.total_decoded_bytes - output.current_line_bytes
            }
        };
        OutputMatchPosition {
            raw: if self.finished {
                self.total_raw_bytes
            } else {
                self.raw_line_start
            },
            utf8: start(&self.utf8),
            fallback: self.fallback.as_ref().map(|fallback| start(&fallback.text)),
        }
    }

    pub(super) fn match_retained_text(&self, position: OutputMatchPosition) -> (&str, bool) {
        let decoded = self.decoded();
        let start = if self.selected_fallback().is_some() {
            position.fallback.unwrap_or(position.utf8)
        } else {
            position.utf8
        };
        let tail_start = decoded.total_decoded_bytes - decoded.tail_text.len();
        if let Some(offset) = start.checked_sub(tail_start) {
            decoded
                .tail_text
                .get(offset..)
                .map_or(("", true), |text| (text, false))
        } else if decoded.tail_starts_at_line_boundary {
            (&decoded.tail_text, true)
        } else {
            (
                decoded
                    .tail_text
                    .split_once('\n')
                    .map_or("", |(_, text)| text),
                true,
            )
        }
    }

    fn retained_source(&self) -> FullOutputSource {
        FullOutputSource::Retained(self.decoded().retained_text())
    }

    fn read_retained_output(&self, max_bytes: usize) -> FullOutput {
        let text = self.decoded().retained_text();
        let mut bytes = text.as_bytes();
        if bytes.len() > max_bytes {
            bytes = &bytes[skip_continuation_bytes(bytes, bytes.len() - max_bytes)..];
        }
        let tail = decode_lossy_slice(bytes);
        let omitted = self.total_bytes().saturating_sub(bytes.len());
        if omitted == 0 {
            return FullOutput {
                content: tail,
                truncated: false,
            };
        }
        FullOutput {
            content: format!("[... {omitted} bytes omitted ...]\n\n{tail}"),
            truncated: true,
        }
    }

    fn should_use_temp_file(&self) -> bool {
        self.total_raw_bytes > self.max_bytes
            || self.total_bytes() > self.max_bytes
            || self.total_lines() > self.max_lines
    }

    fn ensure_temp_file(&mut self) -> &mut OutputFileStream<'a> {
        if self.temp_file.is_none() {
            let mut file = create_output_file_stream(
                self.file_system,
                &self.temp_dir,
                &self.temp_file_prefix,
                ".log",
            );
            for chunk in std::mem::take(&mut self.raw_chunks) {
                file.write(&chunk);
            }
            self.temp_file = Some(file);
        }
        // INFALLIBLE: the file was created above when it was missing.
        self.temp_file.as_mut().expect("temp file exists")
    }
}

#[derive(Clone, Copy)]
pub(super) struct OutputMatchPosition {
    pub(super) raw: usize,
    utf8: usize,
    fallback: Option<usize>,
}

#[derive(Default)]
struct DecodedOutput {
    decoder: Utf8StreamDecoder,
    head_text: Option<String>,
    head_complete: bool,
    tail_text: String,
    tail_bytes: usize,
    tail_starts_at_line_boundary: bool,
    total_decoded_bytes: usize,
    completed_lines: usize,
    total_lines: usize,
    current_line_bytes: usize,
    has_open_line: bool,
}

impl DecodedOutput {
    fn new() -> Self {
        Self {
            tail_starts_at_line_boundary: true,
            ..Self::default()
        }
    }

    fn reset_preview(&mut self) {
        let mut decoder = std::mem::take(&mut self.decoder);
        decoder.decoded_characters = 0;
        decoder.invalid_characters = 0;
        decoder.removed_bytes = 0;
        let head_text = self.head_text.take().map(|mut head| {
            head.clear();
            head
        });
        *self = Self {
            decoder,
            head_text,
            ..Self::new()
        };
    }

    fn decode(&mut self, data: &[u8], stream: bool, max_rolling_bytes: usize) {
        let text = self.decoder.decode_shell(data, stream);
        if text.is_empty() {
            return;
        }

        if !self.head_complete
            && let Some(head) = &mut self.head_text
        {
            let remaining = (max_rolling_bytes / 2).saturating_sub(head.len());
            let end = text.floor_char_boundary(remaining.min(text.len()));
            head.push_str(&text[..end]);
            self.head_complete = end < text.len();
        }

        let bytes = text.len();
        self.total_decoded_bytes += bytes;
        self.tail_text.push_str(&text);
        self.tail_bytes += bytes;
        if self.tail_bytes > max_rolling_bytes * 2 {
            self.trim_tail(max_rolling_bytes);
        }

        let newlines = text.bytes().filter(|byte| *byte == b'\n').count();
        if newlines == 0 {
            self.current_line_bytes += bytes;
            self.has_open_line = true;
        } else {
            self.completed_lines += newlines;
            let tail = text
                .rsplit_once('\n')
                .map_or(text.as_str(), |(_, tail)| tail);
            self.current_line_bytes = tail.len();
            self.has_open_line = !tail.is_empty();
        }
        self.total_lines = self.completed_lines + usize::from(self.has_open_line);
    }

    fn trim_tail(&mut self, max_rolling_bytes: usize) {
        let buffer = self.tail_text.as_bytes();
        if buffer.len() <= max_rolling_bytes {
            self.tail_bytes = buffer.len();
            return;
        }

        let start = skip_continuation_bytes(buffer, buffer.len() - max_rolling_bytes);
        let starts_at_line_boundary = if start == 0 {
            self.tail_starts_at_line_boundary
        } else {
            buffer[start - 1] == b'\n'
        };
        let trimmed = decode_lossy_slice(&buffer[start..]);
        self.tail_starts_at_line_boundary = starts_at_line_boundary;
        self.tail_bytes = trimmed.len();
        self.tail_text = trimmed;
    }

    /// The retained tail, for display and as the fallback of `read_full_output()`. Clipping drops the partial
    /// first line of the tail. When the tail is only the end of one over-long line (plus blank lines), nothing is
    /// left, so it keeps the end of that line instead.
    fn retained_text(&self) -> String {
        let clipped = self.snapshot_text();
        if trim_js(clipped).is_empty() {
            self.tail_text.clone()
        } else {
            clipped.to_owned()
        }
    }

    fn snapshot_text(&self) -> &str {
        if self.tail_starts_at_line_boundary {
            return &self.tail_text;
        }
        match self.tail_text.find('\n') {
            Some(index) => &self.tail_text[index + 1..],
            None => &self.tail_text,
        }
    }
}

pub(super) async fn scan_middle(
    mut reader: impl AsyncRead + Unpin,
    head_limit: usize,
    tail_limit: usize,
    from_start: bool,
) -> io::Result<(String, String)> {
    let mut head = String::new();
    let mut tail = String::new();
    let mut head_open = from_start;
    let mut decoder = Utf8StreamDecoder::default();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        let text = if from_start {
            decoder.decode_shell(&buffer[..read], read != 0)
        } else {
            decoder.decode(&buffer[..read], read != 0)
        };
        if head_open {
            let remaining = head_limit - head.len();
            head.push_str(&text[..text.floor_char_boundary(remaining)]);
            head_open = text.len() < remaining;
        }
        if tail_limit > 0 {
            tail.push_str(&text);
            if read == 0 || tail.len() > tail_limit.saturating_mul(2) {
                let start = tail.ceil_char_boundary(tail.len().saturating_sub(tail_limit));
                tail.drain(..start);
            }
        }
        if read == 0 {
            return Ok((head, tail));
        }
    }
}

fn decode_lossy_slice(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::output_files::StdOutputFileSystem;

    #[test]
    fn binary_ratio_counts_only_decoder_replacements_across_chunks() {
        let dir = tempfile::TempDir::new().unwrap();
        for (chunks, expected) in [
            (&[&b"123456789"[..], b"\xe2", b"\x82"][..], Some(11)),
            (&[&b"\xff"[..], "한😀�������".as_bytes(), b"abc"][..], None),
        ] {
            let mut output = OutputAccumulator::new(
                &StdOutputFileSystem,
                dir.path(),
                OutputAccumulatorOptions::default(),
            );
            for chunk in chunks {
                output.append(chunk).unwrap();
            }
            output.finish();
            output.close_temp_file();
            assert_eq!(output.binary_size(), expected);
        }
    }

    #[test]
    fn fallback_output_and_binary_detection() {
        let dir = tempfile::TempDir::new().unwrap();
        let korean: &[u8] = b"\xc7\xd1\xb1\xdb";
        let long_korean = korean.repeat(5);
        let fallback = Some(encoding_rs::EUC_KR);
        for (chunks, encoding, expected, binary) in [
            (&[korean][..], fallback, "한글", false),
            (&[&korean[..1], &korean[1..]][..], fallback, "한글", false),
            (&[&b"\xc2\xa1"[..], korean][..], fallback, "징한글", false),
            (&[&b"\xea\xa1"[..]][..], fallback, "運", false),
            (&[&b"\xff"[..], korean][..], fallback, "", true),
            (&[long_korean.as_slice(), b"\xff"][..], fallback, "", true),
            (&[korean, b"\0"][..], fallback, "", true),
            (&[&b"\xc2\xa1"[..]][..], fallback, "¡", false),
            (&["한글 �".as_bytes()][..], fallback, "한글 �", false),
            (&[korean][..], None, "", true),
        ] {
            let mut output = OutputAccumulator::new(
                &StdOutputFileSystem,
                dir.path(),
                OutputAccumulatorOptions {
                    fallback_encoding: encoding,
                    ..Default::default()
                },
            );
            for chunk in chunks {
                output.append(chunk).unwrap();
            }
            output.finish();
            output.close_temp_file();
            assert_eq!(
                output.binary_size(),
                binary.then(|| chunks.iter().map(|chunk| chunk.len()).sum()),
                "{chunks:?}",
            );
            if !binary {
                assert_eq!(output.snapshot(false).content, expected, "{chunks:?}");
            }
        }
    }

    #[tokio::test]
    async fn fallback_redecodes_the_prefix_after_output_spills_to_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut output = OutputAccumulator::new(
            &StdOutputFileSystem,
            dir.path(),
            OutputAccumulatorOptions {
                max_bytes: Some(16),
                fallback_encoding: Some(encoding_rs::EUC_KR),
                ..Default::default()
            },
        );
        let prefix = b"\xc2\xa1 prefix\n123456789012345678901234567890\n";
        output.append(&prefix[..10]).unwrap();
        assert_eq!(output.snapshot(false).content, "¡ prefix\n");
        output.append(&prefix[10..]).unwrap();
        assert!(matches!(
            output.snapshot(false).full_output_file,
            Some(OutputFileResult::Saved { .. })
        ));
        output.append(b"\xc7\xd1\xb1\xdb").unwrap();
        output.finish();
        output.close_temp_file();
        assert_eq!(output.binary_size(), None);
        assert!(output.snapshot(false).content.ends_with("한글"));
        let FullOutputSource::File { path, encoding } = output.full_output_source() else {
            panic!("expected the full output file");
        };
        assert_eq!(encoding, Some(encoding_rs::EUC_KR));
        assert_eq!(
            std::fs::read(path).unwrap(),
            [prefix.as_slice(), b"\xc7\xd1\xb1\xdb"].concat()
        );
        let full = output.read_full_output(128).await.unwrap();
        assert_eq!(
            full,
            FullOutput {
                content: "징 prefix\n123456789012345678901234567890\n한글".into(),
                truncated: false,
            }
        );
    }

    #[tokio::test]
    async fn text_is_cleaned_before_inline_and_structured_limits() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut output = OutputAccumulator::new(
            &StdOutputFileSystem,
            dir.path(),
            OutputAccumulatorOptions {
                max_bytes: Some(5),
                ..Default::default()
            },
        );
        output.append(b"\x1b[31mhead\x07\x1b[").unwrap();
        output.append(b"0m\n").unwrap();
        output.finish();
        output.close_temp_file();
        let snapshot = output.snapshot(true);
        assert!(!snapshot.truncation.truncated);
        assert_eq!(snapshot.content, "head\n");
        let full = output.read_full_output(5).await.unwrap();
        assert!(!full.truncated);
        assert_eq!(full.content, "head\n");
    }
}
