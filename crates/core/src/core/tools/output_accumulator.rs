use std::{io, path::PathBuf};

use pixy_identity::TEMP_OUTPUT_PREFIX;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, TruncationOptions, TruncationResult,
    truncate_tail,
};
use crate::utils::{
    output_files::{
        OutputFileResult, OutputFileStream, OutputFileSystem, create_output_file_stream,
    },
    text::trim_js,
};

#[derive(Clone, Debug, Default)]
pub struct OutputAccumulatorOptions {
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
    pub temp_file_prefix: Option<String>,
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

/// A streaming UTF-8 decoder with the replacement and BOM rules of `TextDecoder`.
#[derive(Debug, Default)]
pub struct Utf8StreamDecoder {
    pending: Vec<u8>,
    started: bool,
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
                            position += length;
                        }
                        None if stream => {
                            self.pending = buffer[position..].to_vec();
                            position = buffer.len();
                        }
                        None => {
                            out.push('\u{fffd}');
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

/// Incrementally tracks streaming output with bounded memory.
///
/// Appends decode chunks with a streaming UTF-8 decoder, keeps only a decoded tail for display snapshots, and
/// opens a temp file when the full output needs to be preserved.
pub struct OutputAccumulator<'a> {
    max_lines: usize,
    max_bytes: usize,
    max_rolling_bytes: usize,
    temp_file_prefix: String,
    file_system: &'a dyn OutputFileSystem,
    temp_dir: PathBuf,
    decoder: Utf8StreamDecoder,

    raw_chunks: Vec<Vec<u8>>,
    tail_text: String,
    tail_bytes: usize,
    tail_starts_at_line_boundary: bool,
    total_raw_bytes: usize,
    total_decoded_bytes: usize,
    completed_lines: usize,
    total_lines: usize,
    current_line_bytes: usize,
    has_open_line: bool,
    finished: bool,

    temp_file: Option<OutputFileStream<'a>>,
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
            decoder: Utf8StreamDecoder::default(),
            raw_chunks: Vec::new(),
            tail_text: String::new(),
            tail_bytes: 0,
            tail_starts_at_line_boundary: true,
            total_raw_bytes: 0,
            total_decoded_bytes: 0,
            completed_lines: 0,
            total_lines: 0,
            current_line_bytes: 0,
            has_open_line: false,
            finished: false,
            temp_file: None,
        }
    }

    pub fn append(&mut self, data: &[u8]) -> Result<(), String> {
        if self.finished {
            return Err("Cannot append to a finished output accumulator".into());
        }

        self.total_raw_bytes += data.len();
        let text = self.decoder.decode(data, true);
        self.append_decoded_text(&text);

        if self.temp_file.is_some() || self.should_use_temp_file() {
            self.ensure_temp_file().write(data);
        } else if !data.is_empty() {
            self.raw_chunks.push(data.to_vec());
        }
        Ok(())
    }

    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let text = self.decoder.decode(&[], false);
        self.append_decoded_text(&text);
        if self.should_use_temp_file() {
            self.ensure_temp_file();
        }
    }

    pub fn snapshot(&mut self, persist_if_truncated: bool) -> OutputSnapshot {
        let tail_truncation = truncate_tail(
            &self.retained_text(),
            TruncationOptions {
                max_lines: Some(self.max_lines),
                max_bytes: Some(self.max_bytes),
            },
        );
        let truncated =
            self.total_lines > self.max_lines || self.total_decoded_bytes > self.max_bytes;
        let truncated_by = truncated.then(|| {
            tail_truncation
                .truncated_by
                .unwrap_or(if self.total_decoded_bytes > self.max_bytes {
                    TruncatedBy::Bytes
                } else {
                    TruncatedBy::Lines
                })
        });
        let truncation = TruncationResult {
            truncated,
            truncated_by,
            total_lines: self.total_lines,
            total_bytes: self.total_decoded_bytes,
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
            full_output_file: self.temp_file.as_ref().map(|file| file.result().clone()),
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
            let raw: Vec<u8> = self.raw_chunks.concat();
            return Ok(FullOutput {
                content: decode_utf8(&raw),
                truncated: false,
            });
        };
        let path = match file.result() {
            OutputFileResult::Failed { .. } => return Ok(self.read_retained_output(max_bytes)),
            OutputFileResult::Saved { path } => path.clone(),
        };
        let mut file = tokio::fs::File::open(&path).await?;
        let size = usize::try_from(file.metadata().await?.len()).unwrap_or(usize::MAX);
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
        self.current_line_bytes
    }

    fn append_decoded_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }

        let bytes = text.len();
        self.total_decoded_bytes += bytes;
        self.tail_text.push_str(text);
        self.tail_bytes += bytes;
        if self.tail_bytes > self.max_rolling_bytes * 2 {
            self.trim_tail();
        }

        let newlines = text.bytes().filter(|byte| *byte == b'\n').count();
        if newlines == 0 {
            self.current_line_bytes += bytes;
            self.has_open_line = true;
        } else {
            self.completed_lines += newlines;
            let tail = text.rsplit_once('\n').map_or(text, |(_, tail)| tail);
            self.current_line_bytes = tail.len();
            self.has_open_line = !tail.is_empty();
        }
        self.total_lines = self.completed_lines + usize::from(self.has_open_line);
    }

    fn trim_tail(&mut self) {
        let buffer = self.tail_text.as_bytes();
        if buffer.len() <= self.max_rolling_bytes {
            self.tail_bytes = buffer.len();
            return;
        }

        let start = skip_continuation_bytes(buffer, buffer.len() - self.max_rolling_bytes);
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

    fn read_retained_output(&self, max_bytes: usize) -> FullOutput {
        let text = self.retained_text();
        let mut bytes = text.as_bytes();
        if bytes.len() > max_bytes {
            bytes = &bytes[skip_continuation_bytes(bytes, bytes.len() - max_bytes)..];
        }
        let tail = decode_lossy_slice(bytes);
        let omitted = self.total_decoded_bytes.saturating_sub(bytes.len());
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

    fn snapshot_text(&self) -> &str {
        if self.tail_starts_at_line_boundary {
            return &self.tail_text;
        }
        match self.tail_text.find('\n') {
            Some(index) => &self.tail_text[index + 1..],
            None => &self.tail_text,
        }
    }

    fn should_use_temp_file(&self) -> bool {
        self.total_raw_bytes > self.max_bytes
            || self.total_decoded_bytes > self.max_bytes
            || self.total_lines > self.max_lines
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

fn decode_lossy_slice(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
