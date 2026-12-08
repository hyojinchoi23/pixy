use std::collections::VecDeque;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::core::{
    settings_schema::BashOutputShape,
    tools::{
        output_accumulator::{Utf8StreamDecoder, scan_middle},
        truncate::format_size,
    },
};

const CUT_NOTICE_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OutputShape {
    pub kind: BashOutputShape,
    pub line_bytes: Option<usize>,
    pub inline_bytes: Option<usize>,
    pub head_percent: Option<usize>,
}

impl OutputShape {
    pub(super) fn from_bash_settings(settings: &Value) -> Self {
        let positive = |key: &str| {
            settings
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0)
        };
        Self {
            kind: BashOutputShape::from_settings(settings),
            line_bytes: positive("lineBytes"),
            inline_bytes: positive("inlineBytes"),
            head_percent: positive("headPercent").filter(|percent| *percent < 100),
        }
    }

    fn head_share(self, total: usize) -> usize {
        total * self.head_percent.unwrap_or(50) / 100
    }

    pub(super) fn reshapes(self) -> bool {
        self.kind != BashOutputShape::Tail || self.line_bytes.is_some()
    }
}

pub(super) struct ShapeLimits<'a> {
    pub total_lines: usize,
    pub total_bytes: usize,
    pub max_bytes: usize,
    pub max_lines: usize,
    pub full_output: Result<&'a str, &'a str>,
    pub power_shell: bool,
}

struct ScannedLine {
    number: usize,
    prefix: String,
    bytes: usize,
}

/// The lines of an output that can still be shown: a run from its start and a run from its end.
pub(super) struct ScannedOutput {
    head: Vec<ScannedLine>,
    tail: VecDeque<ScannedLine>,
    lines: usize,
    middle: Option<(String, String)>,
}

struct Scanner {
    keep: usize,
    head_bytes: usize,
    head_lines: usize,
    tail_bytes: usize,
    tail_lines: usize,
    head_open: bool,
    head_used: usize,
    tail_used: usize,
    prefix: Vec<u8>,
    line_bytes: usize,
    open_line: bool,
    output: ScannedOutput,
}

impl Scanner {
    fn cost(&self, bytes: usize) -> usize {
        if bytes > self.keep {
            self.keep + 1 + CUT_NOTICE_BYTES
        } else {
            bytes + 1
        }
    }

    fn push(&mut self, data: &[u8]) {
        for (index, part) in data.split(|byte| *byte == b'\n').enumerate() {
            if index > 0 {
                self.finish_line();
            }
            if !part.is_empty() {
                let room = self.keep.saturating_sub(self.prefix.len());
                self.prefix.extend_from_slice(&part[..part.len().min(room)]);
                self.line_bytes += part.len();
                self.open_line = true;
            }
        }
    }

    fn finish_line(&mut self) {
        self.output.lines += 1;
        let line = ScannedLine {
            number: self.output.lines,
            prefix: decode_prefix(&self.prefix, self.line_bytes > self.prefix.len()),
            bytes: self.line_bytes,
        };
        self.prefix.clear();
        self.line_bytes = 0;
        self.open_line = false;
        let cost = self.cost(line.bytes);
        if self.head_open {
            if self.output.head.len() < self.head_lines && self.head_used + cost <= self.head_bytes
            {
                self.head_used += cost;
                self.output.head.push(line);
                return;
            }
            self.head_open = false;
        }
        self.tail_used += cost;
        self.output.tail.push_back(line);
        while self.output.tail.len() > 1
            && (self.tail_used > self.tail_bytes || self.output.tail.len() > self.tail_lines)
        {
            if let Some(dropped) = self.output.tail.pop_front() {
                self.tail_used -= self.cost(dropped.bytes);
            }
        }
    }
}

fn decode_prefix(bytes: &[u8], cut: bool) -> String {
    let text = String::from_utf8_lossy(bytes);
    if cut {
        text.trim_end_matches('\u{fffd}').to_owned()
    } else {
        text.into_owned()
    }
}

/// Read a whole output once, keeping at most `line_bytes` (or the inline limit) of each line. `from_start` is
/// false when the reader holds only the end of the output.
pub(super) async fn scan_output(
    mut reader: impl AsyncRead + Unpin,
    shape: OutputShape,
    max_bytes: usize,
    max_lines: usize,
    from_start: bool,
) -> std::io::Result<ScannedOutput> {
    if shape.kind == BashOutputShape::Middle {
        return Ok(ScannedOutput {
            head: Vec::new(),
            tail: VecDeque::new(),
            lines: 0,
            middle: Some(
                scan_middle(
                    reader,
                    shape.head_share(max_bytes),
                    max_bytes - shape.head_share(max_bytes),
                    from_start,
                )
                .await?,
            ),
        });
    }
    let head = shape.kind == BashOutputShape::HeadTail && from_start;
    let mut scanner = Scanner {
        keep: shape.line_bytes.unwrap_or(max_bytes).min(max_bytes),
        head_bytes: if head { shape.head_share(max_bytes) } else { 0 },
        head_lines: if head { shape.head_share(max_lines) } else { 0 },
        tail_bytes: max_bytes,
        tail_lines: max_lines,
        head_open: true,
        head_used: 0,
        tail_used: 0,
        prefix: Vec::new(),
        line_bytes: 0,
        open_line: false,
        output: ScannedOutput {
            head: Vec::new(),
            tail: VecDeque::new(),
            lines: 0,
            middle: None,
        },
    };
    let mut buffer = vec![0u8; 64 * 1024];
    let mut decoder = Utf8StreamDecoder::default();
    loop {
        let read = reader.read(&mut buffer).await?;
        if from_start {
            let text = decoder.decode_shell(&buffer[..read], read != 0);
            scanner.push(text.as_bytes());
        } else {
            scanner.push(&buffer[..read]);
        }
        if read == 0 {
            break;
        }
    }
    if scanner.open_line {
        scanner.finish_line();
    }
    Ok(scanner.output)
}

fn quoted_path(path: &str, power_shell: bool) -> String {
    if path
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':'))
    {
        return path.to_owned();
    }
    if power_shell {
        format!("'{}'", path.replace('\'', "''"))
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn render(line: &ScannedLine, number: usize, limit: usize) -> (String, bool) {
    if line.bytes <= limit {
        return (line.prefix.clone(), false);
    }
    let end = floor_char_boundary(&line.prefix, limit);
    (
        format!(
            "{} …[line {number} cut: {} of {}]",
            &line.prefix[..end],
            format_size(end),
            format_size(line.bytes)
        ),
        true,
    )
}

/// The text the model sees for an output, or `None` when the shape changes nothing.
pub(super) fn shape_output(
    scanned: &ScannedOutput,
    shape: OutputShape,
    limits: &ShapeLimits<'_>,
) -> Option<String> {
    if let Some((head, tail)) = &scanned.middle {
        if limits.total_bytes <= limits.max_bytes {
            return None;
        }
        let omitted = limits.total_bytes.saturating_sub(head.len() + tail.len());
        let where_saved = match limits.full_output {
            Ok(path) => format!("full output: {path}"),
            Err(error) => format!("Could not save the full output: {error}"),
        };
        return Some(format!(
            "{head}\n…[{omitted} bytes truncated; {where_saved}]…\n{tail}"
        ));
    }
    if limits.total_bytes <= limits.max_bytes && limits.total_lines <= limits.max_lines {
        return None;
    }
    let offset = limits.total_lines.saturating_sub(scanned.lines);
    let line_limit = shape.line_bytes.unwrap_or(usize::MAX);
    let mut clipped = 0usize;
    let mut used_bytes = 0usize;
    let mut head = Vec::new();
    for line in &scanned.head {
        let (text, cut) = render(line, line.number + offset, line_limit);
        clipped += usize::from(cut);
        used_bytes += text.len() + 1;
        head.push((line.number + offset, text));
    }
    let last_head = head.last().map_or(0, |(number, _)| *number);
    let mut tail = Vec::new();
    for line in scanned.tail.iter().rev() {
        let number = line.number + offset;
        if head.len() + tail.len() >= limits.max_lines {
            break;
        }
        let remaining = limits.max_bytes.saturating_sub(used_bytes);
        let (text, cut) = render(line, number, line_limit);
        if text.len() + 1 > remaining {
            if tail.is_empty() && remaining > CUT_NOTICE_BYTES {
                let (text, _) = render(line, number, remaining - CUT_NOTICE_BYTES);
                clipped += 1;
                tail.push((number, text));
            }
            break;
        }
        clipped += usize::from(cut);
        used_bytes += text.len() + 1;
        tail.push((number, text));
    }
    tail.reverse();

    let first_tail = tail
        .first()
        .map_or(limits.total_lines + 1, |(number, _)| *number);
    let omitted = first_tail.saturating_sub(last_head + 1);
    let mut parts: Vec<String> = head.into_iter().map(|(_, text)| text).collect();
    if omitted > 0 {
        let first = last_head + 1;
        let last = first_tail - 1;
        let notice = match limits
            .full_output
            .map(|path| quoted_path(path, limits.power_shell))
        {
            Ok(path) if limits.power_shell => format!(
                "[... lines {first}-{last} omitted ({omitted} of {} lines, {} total). Full output: {path}. Read part: Get-Content {path} | Select-Object -Skip {} -First 200; search: Select-String -Path {path} -Pattern PATTERN]",
                limits.total_lines,
                format_size(limits.total_bytes),
                first - 1,
            ),
            Ok(path) => format!(
                "[... lines {first}-{last} omitted ({omitted} of {} lines, {} total). Full output: {path}. Read part: sed -n '{first},{}p' {path}; search: rg -n PATTERN {path}]",
                limits.total_lines,
                format_size(limits.total_bytes),
                (first + 199).min(last),
            ),
            Err(error) => format!(
                "[... lines {first}-{last} omitted ({omitted} of {} lines). Could not save the full output: {error}]",
                limits.total_lines
            ),
        };
        parts.push(notice);
    }
    parts.extend(tail.into_iter().map(|(_, text)| text));
    let mut text = parts.join("\n");
    if clipped > 0 {
        let plural = if clipped == 1 { "" } else { "s" };
        let notice = match limits
            .full_output
            .map(|path| quoted_path(path, limits.power_shell))
        {
            Ok(path) if limits.power_shell => format!(
                "[{clipped} long line{plural} cut. Full output: {path}; one line: -join (Get-Content {path} -TotalCount N)[-1][0..3999]]"
            ),
            Ok(path) => format!(
                "[{clipped} long line{plural} cut. Full output: {path}; one line: sed -n 'Np' {path} | cut -c1-4000]"
            ),
            Err(error) => {
                format!(
                    "[{clipped} long line{plural} cut. Could not save the full output: {error}]"
                )
            }
        };
        text.push_str("\n\n");
        text.push_str(&notice);
    }
    Some(text)
}
