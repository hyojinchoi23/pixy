use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::{
    StreamExt,
    stream::{self, BoxStream},
};
use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::types::{
    ConstrainedSampling, ImageContent, InputContent, InputModality, Model, ModelImageResizeOptions,
};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use super::path_utils::{FileError, FileFuture, resolve_read_path_async};
use super::shared::{
    abortable, js_number, number_arg, string_arg, text_result, throw_if_aborted, truncation_value,
};
use super::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, TruncationResult, format_size, truncate_head,
};
use super::{SystemPromptContribution, strict_sampling};
use super::{declared_tool, set_constrained_sampling};
use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};
use crate::utils::{
    image_process::{ProcessImageOptions, ProcessImageResult, process_image},
    image_resize::ImageResizeOptions,
    mime::detect_supported_image_mime_type_from_file,
};

pub const READ_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Read file contents",
        guidelines: &["Use read to examine files instead of cat or sed."],
    };

const STREAM_CHUNK_BYTES: usize = 64 * 1024;

pub type ReadStream<'a> = BoxStream<'a, Result<Vec<u8>, FileError>>;

/// Pluggable operations for the read tool. Override these to delegate file reading to remote systems.
pub trait ReadOperations: Send + Sync {
    fn read_file<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Vec<u8>>;

    fn access<'a>(&'a self, path: &'a Path) -> FileFuture<'a, ()>;

    fn detect_image_mime_type<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    /// Stream file contents in chunks. When present, text files are read through it and only the lines
    /// that will be shown are kept in memory; otherwise `read_file` loads the whole file.
    fn create_read_stream<'a>(
        &'a self,
        _path: &'a Path,
        _signal: Option<CancellationToken>,
    ) -> Option<ReadStream<'a>> {
        None
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalReadOperations;

struct LocalChunks {
    path: PathBuf,
    file: Option<tokio::fs::File>,
    remaining: Option<u64>,
    opened: bool,
    finished: bool,
}

async fn open_local_file(path: &Path) -> Result<(tokio::fs::File, std::fs::Metadata), FileError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|error| FileError::from_io(&error, "open", path))?;
    let metadata = file
        .metadata()
        .await
        .map_err(|error| FileError::from_io(&error, "fstat", path))?;
    Ok((file, metadata))
}

async fn next_local_chunk(
    mut state: LocalChunks,
) -> Option<(Result<Vec<u8>, FileError>, LocalChunks)> {
    if state.finished {
        return None;
    }
    if !state.opened {
        state.opened = true;
        match open_local_file(&state.path).await {
            Ok((file, metadata)) => {
                state.remaining =
                    (metadata.is_file() && metadata.len() > 0).then_some(metadata.len());
                state.file = Some(file);
            }
            Err(error) => {
                state.finished = true;
                return Some((Err(error), state));
            }
        }
    }
    let want = state.remaining.map_or(STREAM_CHUNK_BYTES, |remaining| {
        usize::try_from(remaining).map_or(STREAM_CHUNK_BYTES, |remaining| {
            remaining.min(STREAM_CHUNK_BYTES)
        })
    });
    if want == 0 {
        return None;
    }
    let mut buffer = vec![0u8; want];
    let read = state.file.as_mut()?.read(&mut buffer).await;
    match read {
        Ok(0) => None,
        Ok(count) => {
            buffer.truncate(count);
            if let Some(remaining) = state.remaining.as_mut() {
                *remaining = remaining.saturating_sub(count as u64);
            }
            Some((Ok(buffer), state))
        }
        Err(error) => {
            state.finished = true;
            Some((Err(FileError::from_io(&error, "read", &state.path)), state))
        }
    }
}

pub fn read_local_file_chunks(path: &Path) -> ReadStream<'static> {
    stream::unfold(
        LocalChunks {
            path: path.to_path_buf(),
            file: None,
            remaining: None,
            opened: false,
            finished: false,
        },
        next_local_chunk,
    )
    .boxed()
}

impl ReadOperations for LocalReadOperations {
    fn read_file<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async move {
            tokio::fs::read(path)
                .await
                .map_err(|error| FileError::from_io(&error, "open", path))
        })
    }

    fn access<'a>(&'a self, path: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async move {
            tokio::fs::File::open(path)
                .await
                .map(drop)
                .map_err(|error| FileError::from_io(&error, "access", path))
        })
    }

    fn detect_image_mime_type<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Option<String>> {
        Box::pin(async move {
            detect_supported_image_mime_type_from_file(path)
                .await
                .map(|mime| mime.map(str::to_owned))
                .map_err(|error| FileError::from_io(&error, "open", path))
        })
    }

    fn create_read_stream<'a>(
        &'a self,
        path: &'a Path,
        _signal: Option<CancellationToken>,
    ) -> Option<ReadStream<'a>> {
        Some(read_local_file_chunks(path))
    }
}

#[derive(Clone, Default)]
pub struct ReadToolOptions {
    pub auto_resize_images: Option<bool>,
    pub resize_options: Option<ModelImageResizeOptions>,
    pub operations: Option<Arc<dyn ReadOperations>>,
}

impl fmt::Debug for ReadToolOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReadToolOptions")
            .field("auto_resize_images", &self.auto_resize_images)
            .field("resize_options", &self.resize_options)
            .field("operations", &self.operations.is_some())
            .finish()
    }
}

pub struct ReadContext<'a> {
    pub operations: &'a dyn ReadOperations,
    pub auto_resize_images: bool,
    pub fallback_resize_options: Option<&'a ModelImageResizeOptions>,
    pub model: Option<&'a Model>,
    pub cwd: &'a Path,
    pub home_dir: &'a Path,
    pub signal: Option<&'a CancellationToken>,
}

struct SelectedLines {
    total_file_lines: usize,
    truncation: TruncationResult,
    first_line_bytes: usize,
    selected_before_eof: bool,
}

struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    fn decode(&mut self, chunk: &[u8]) -> String {
        let joined;
        let mut input: &[u8] = if self.pending.is_empty() {
            chunk
        } else {
            self.pending.extend_from_slice(chunk);
            joined = std::mem::take(&mut self.pending);
            &joined
        };
        let mut output = String::with_capacity(input.len());
        loop {
            match std::str::from_utf8(input) {
                Ok(valid) => {
                    output.push_str(valid);
                    break;
                }
                Err(error) => {
                    let valid_up_to = error.valid_up_to();
                    output.push_str(&String::from_utf8_lossy(&input[..valid_up_to]));
                    match error.error_len() {
                        Some(invalid) => {
                            output.push('\u{fffd}');
                            input = &input[valid_up_to + invalid..];
                        }
                        None => {
                            self.pending = input[valid_up_to..].to_vec();
                            break;
                        }
                    }
                }
            }
        }
        output
    }

    fn finish(&mut self) -> String {
        if std::mem::take(&mut self.pending).is_empty() {
            String::new()
        } else {
            "\u{fffd}".to_owned()
        }
    }
}

struct LineSelector {
    start_line: usize,
    end_line: usize,
    stored_lines: Vec<String>,
    stored_bytes: usize,
    stored_past_caps: bool,
    line: usize,
    selected_lines: usize,
    selected_bytes: usize,
    first_line_bytes: usize,
    last_line_empty: bool,
    pieces: Option<String>,
    line_bytes: usize,
    line_has_text: bool,
}

impl LineSelector {
    fn new(start_line: usize, limit: Option<usize>) -> Self {
        Self {
            start_line,
            end_line: limit.map_or(usize::MAX, |limit| start_line.saturating_add(limit)),
            stored_lines: Vec::new(),
            stored_bytes: 0,
            stored_past_caps: false,
            line: 0,
            selected_lines: 0,
            selected_bytes: 0,
            first_line_bytes: 0,
            last_line_empty: true,
            pieces: Some(String::new()),
            line_bytes: 0,
            line_has_text: false,
        }
    }

    fn is_selected(&self) -> bool {
        self.line >= self.start_line && self.line < self.end_line
    }

    fn append_to_line(&mut self, piece: &str) {
        self.line_has_text = true;
        let Some(pieces) = self.pieces.as_mut() else {
            return;
        };
        if self.line_bytes <= DEFAULT_MAX_BYTES {
            pieces.push_str(piece);
        }
        self.line_bytes += piece.len();
    }

    fn finish_line(&mut self) {
        if let Some(text) = self.pieces.take() {
            if self.selected_lines == 0 {
                self.first_line_bytes = self.line_bytes;
            }
            if self.stored_lines.len() > DEFAULT_MAX_LINES || self.stored_bytes > DEFAULT_MAX_BYTES
            {
                self.stored_past_caps = true;
            }
            self.stored_bytes += text.len() + usize::from(!self.stored_lines.is_empty());
            self.stored_lines.push(text);
        }
        self.selected_lines += 1;
        self.last_line_empty = !self.line_has_text;
        self.pieces = (!self.stored_past_caps).then(String::new);
        self.line_bytes = 0;
        self.line_has_text = false;
    }

    fn select(&mut self, text: &str) {
        let mut position = 0;
        let mut selection_start: Option<usize> = None;
        loop {
            let selected = self.is_selected();
            if selected && selection_start.is_none() {
                selection_start = Some(position);
            }
            let newline = text[position..].find('\n').map(|index| position + index);
            let end = newline.unwrap_or(text.len());
            if selected && end > position {
                self.append_to_line(&text[position..end]);
            }
            let Some(newline) = newline else {
                break;
            };
            if selected {
                self.finish_line();
                if self.line + 1 == self.end_line
                    && let Some(start) = selection_start.take()
                {
                    self.selected_bytes += newline - start;
                }
            }
            self.line += 1;
            position = newline + 1;
        }
        if let Some(start) = selection_start {
            self.selected_bytes += text.len() - start;
        }
    }

    fn finish(mut self) -> SelectedLines {
        if self.is_selected() {
            self.finish_line();
        }
        let mut truncation = truncate_head(&self.stored_lines.join("\n"), Default::default());
        truncation.total_lines = if self.selected_bytes == 0 {
            0
        } else {
            self.selected_lines - usize::from(self.last_line_empty)
        };
        truncation.total_bytes = self.selected_bytes;
        SelectedLines {
            total_file_lines: self.line + 1,
            truncation,
            first_line_bytes: self.first_line_bytes,
            selected_before_eof: self.selected_lines > 0 && self.end_line <= self.line,
        }
    }
}

async fn select_lines_from_stream(
    mut chunks: ReadStream<'_>,
    start_line: usize,
    limit: Option<usize>,
    signal: Option<&CancellationToken>,
) -> Result<SelectedLines, String> {
    let mut decoder = Utf8Decoder::new();
    let mut selector = LineSelector::new(start_line, limit);
    while let Some(chunk) = chunks.next().await {
        throw_if_aborted(signal)?;
        let chunk = chunk.map_err(|error| error.message)?;
        selector.select(&decoder.decode(&chunk));
    }
    selector.select(&decoder.finish());
    Ok(selector.finish())
}

fn js_slice_bound(value: f64, len: usize) -> usize {
    let truncated = if value.is_nan() { 0.0 } else { value.trunc() };
    if truncated < 0.0 {
        (len as f64 + truncated).max(0.0) as usize
    } else {
        truncated.min(len as f64) as usize
    }
}

fn select_lines_from_buffer(buffer: &[u8], start_line: f64, limit: Option<f64>) -> SelectedLines {
    let text = String::from_utf8_lossy(buffer);
    let all_lines: Vec<&str> = text.split('\n').collect();
    let len = all_lines.len();
    let from = js_slice_bound(start_line, len);
    let to = limit.map_or(len, |limit| {
        js_slice_bound((start_line + limit).min(len as f64), len)
    });
    let selected = if from < to {
        all_lines[from..to].join("\n")
    } else {
        String::new()
    };
    let truncation = truncate_head(&selected, Default::default());
    let first_line_bytes = if truncation.first_line_exceeds_limit {
        all_lines.get(from).map_or(0, |line| line.len())
    } else {
        0
    };
    SelectedLines {
        total_file_lines: len,
        truncation,
        first_line_bytes,
        selected_before_eof: from < to && to < len,
    }
}

fn is_streamable_range(offset: Option<f64>, limit: Option<f64>) -> bool {
    offset.is_none_or(|offset| offset.fract() == 0.0)
        && limit.is_none_or(|limit| limit.fract() == 0.0 && limit >= 0.0)
}

fn number_text_lines(source: &str, first_line: usize, include_final_empty: bool) -> String {
    let mut output = String::with_capacity(source.len());
    let mut number = first_line;
    for line in source.split_inclusive('\n') {
        output.push_str(&number.to_string());
        output.push('|');
        output.push_str(line);
        number += 1;
    }
    if include_final_empty && (source.is_empty() || source.ends_with('\n')) {
        output.push_str(&number.to_string());
        output.push('|');
    }
    output
}

pub(crate) fn resize_options_from_model(options: &ModelImageResizeOptions) -> ImageResizeOptions {
    ImageResizeOptions {
        max_width: options
            .max_width
            .and_then(|value| u32::try_from(value).ok()),
        max_height: options
            .max_height
            .and_then(|value| u32::try_from(value).ok()),
        max_bytes: options
            .max_bytes
            .and_then(|value| u64::try_from(value).ok()),
        jpeg_quality: options
            .jpeg_quality
            .and_then(|value| u8::try_from(value).ok()),
    }
}

fn read_output(content: &[InputContent]) -> Value {
    let text = content
        .iter()
        .find_map(|block| match block {
            InputContent::Text(text) => Some(text.text.clone()),
            InputContent::Image(_) => None,
        })
        .unwrap_or_default();
    let image = content.iter().find_map(|block| match block {
        InputContent::Image(image) => Some(image),
        InputContent::Text(_) => None,
    });
    match image {
        Some(image) => json!({
            "type": "image",
            "data": image.data,
            "mimeType": image.mime_type,
            "note": text,
        }),
        None => Value::String(text),
    }
}

async fn read_image(
    context: &ReadContext<'_>,
    absolute_path: &Path,
    mime_type: &str,
) -> Result<AgentToolResult, String> {
    let buffer = context
        .operations
        .read_file(absolute_path)
        .await
        .map_err(|error| error.message)?;
    let resize = context
        .model
        .and_then(|model| model.input_limits.as_ref())
        .and_then(|limits| limits.images.as_ref())
        .and_then(|images| images.resize.as_ref())
        .or(context.fallback_resize_options);
    let options = ProcessImageOptions {
        auto_resize_images: Some(context.auto_resize_images),
        resize_options: resize.map(resize_options_from_model),
    };
    let mut details = Map::new();
    let content = match process_image(&buffer, mime_type, Some(&options)).await {
        ProcessImageResult::Failed { message } => vec![InputContent::Text(
            format!("Read image file [{mime_type}]\n{message}")
                .as_str()
                .into(),
        )],
        ProcessImageResult::Ok {
            data,
            mime_type,
            hints,
        } => {
            let mut note = format!("Read image file [{mime_type}]");
            if !hints.is_empty() {
                note.push('\n');
                note.push_str(&hints.join("\n"));
            }
            if let Some(model) = context.model
                && !model.input.contains(&InputModality::Image)
            {
                details.insert("imageUnsupportedByModel".to_owned(), json!(model.id));
            }
            vec![
                InputContent::Text(note.as_str().into()),
                InputContent::Image(ImageContent { data, mime_type }),
            ]
        }
    };
    Ok(AgentToolResult {
        structured_content: Some(read_output(&content)),
        content: Some(content),
        details: (!details.is_empty()).then_some(Value::Object(details)),
        ..AgentToolResult::default()
    })
}

async fn read_text(
    context: &ReadContext<'_>,
    absolute_path: &Path,
    path: &str,
    offset: Option<f64>,
    limit: Option<f64>,
) -> Result<AgentToolResult, String> {
    let start_line = offset
        .filter(|offset| *offset != 0.0)
        .map_or(0.0, |offset| (offset - 1.0).max(0.0));
    let start_line_display = start_line + 1.0;
    let signal = context.signal;
    let stream = if is_streamable_range(offset, limit) {
        context
            .operations
            .create_read_stream(absolute_path, signal.cloned())
    } else {
        None
    };
    let selected = match stream {
        Some(stream) => {
            select_lines_from_stream(
                stream,
                start_line as usize,
                limit.map(|limit| limit as usize),
                signal,
            )
            .await?
        }
        None => {
            let buffer = context
                .operations
                .read_file(absolute_path)
                .await
                .map_err(|error| error.message)?;
            select_lines_from_buffer(&buffer, start_line, limit)
        }
    };
    throw_if_aborted(signal)?;
    let SelectedLines {
        total_file_lines,
        truncation,
        first_line_bytes,
        selected_before_eof,
    } = selected;
    let total = total_file_lines as f64;
    if start_line >= total {
        return Err(format!(
            "Offset {} is beyond end of file ({total_file_lines} lines total)",
            js_number(offset.unwrap_or(0.0))
        ));
    }
    let user_limited_lines = limit.map(|limit| (start_line + limit).min(total) - start_line);
    let mut details = Map::new();
    let (output, script_text) = if truncation.first_line_exceeds_limit {
        let first_line_size = format_size(first_line_bytes);
        let display = js_number(start_line_display);
        details.insert("truncation".to_owned(), truncation_value(&truncation)?);
        let message = format!(
            "[Line {display} is {first_line_size}, exceeds {} limit. Use bash: sed -n '{display}p' {path} | head -c {DEFAULT_MAX_BYTES}]",
            format_size(DEFAULT_MAX_BYTES)
        );
        (message.clone(), message)
    } else {
        let notice = if truncation.truncated {
            details.insert("truncation".to_owned(), truncation_value(&truncation)?);
            let end_line_display = start_line_display + truncation.output_lines as f64 - 1.0;
            let next_offset = js_number(end_line_display + 1.0);
            let start = js_number(start_line_display);
            let end = js_number(end_line_display);
            if truncation.truncated_by == Some(TruncatedBy::Lines) {
                format!(
                    "\n\n[Showing lines {start}-{end} of {total_file_lines}. Use offset={next_offset} to continue.]"
                )
            } else {
                format!(
                    "\n\n[Showing lines {start}-{end} of {total_file_lines} ({} limit). Use offset={next_offset} to continue.]",
                    format_size(DEFAULT_MAX_BYTES)
                )
            }
        } else if let Some(limited) =
            user_limited_lines.filter(|limited| start_line + limited < total)
        {
            let remaining = js_number(total - (start_line + limited));
            let next_offset = js_number(start_line + limited + 1.0);
            format!("\n\n[{remaining} more lines in file. Use offset={next_offset} to continue.]")
        } else {
            String::new()
        };
        let numbered = number_text_lines(
            &truncation.content,
            start_line as usize + 1,
            truncation.truncated || selected_before_eof,
        );
        (numbered + &notice, truncation.content + &notice)
    };
    let mut result = text_result(output, details);
    result.structured_content = Some(Value::String(script_text));
    Ok(result)
}

pub async fn execute_read(
    context: &ReadContext<'_>,
    input: &Value,
) -> Result<AgentToolResult, String> {
    let path = string_arg(input, "Read", "path")?;
    let offset = number_arg(input, "Read", "offset")?;
    let limit = number_arg(input, "Read", "limit")?;
    abortable(context.signal, async {
        let absolute_path = resolve_read_path_async(path, context.cwd, context.home_dir)
            .await
            .map_err(|error| error.to_string())?;
        throw_if_aborted(context.signal)?;
        context
            .operations
            .access(&absolute_path)
            .await
            .map_err(|error| error.message)?;
        throw_if_aborted(context.signal)?;
        let mime_type = context
            .operations
            .detect_image_mime_type(&absolute_path)
            .await
            .map_err(|error| error.message)?;
        match mime_type {
            Some(mime_type) => read_image(context, &absolute_path, &mime_type).await,
            None => read_text(context, &absolute_path, path, offset, limit).await,
        }
    })
    .await
}

pub fn create_read_tool_definition(options: Option<&ReadToolOptions>) -> ToolDefinition {
    let operations: Arc<dyn ReadOperations> = options
        .and_then(|options| options.operations.clone())
        .unwrap_or_else(|| Arc::new(LocalReadOperations));
    let auto_resize_images = options
        .and_then(|options| options.auto_resize_images)
        .unwrap_or(true);
    let fallback_resize_options = options.and_then(|options| options.resize_options.clone());
    let mut definition = declared_tool(
        "read",
        format!(
            "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
            DEFAULT_MAX_BYTES / 1024
        ),
        json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": {"type": "string", "description": "Path to the file to read (relative or absolute)"},
                "offset": {"type": "number", "description": "Line number to start reading from (1-indexed)"},
                "limit": {"type": "number", "description": "Maximum number of lines to read"}
            }
        }),
    );
    definition.options.prompt_snippet =
        Some(READ_TOOL_SYSTEM_PROMPT_CONTRIBUTION.snippet.to_owned());
    definition.options.prompt_guidelines = READ_TOOL_SYSTEM_PROMPT_CONTRIBUTION.guidelines_vec();
    definition.options.output_schema = Some(json!({
        "anyOf": [
            {"type": "string"},
            {
                "type": "object",
                "required": ["type", "data", "mimeType", "note"],
                "properties": {
                    "type": {"type": "string", "const": "image"},
                    "data": {"type": "string"},
                    "mimeType": {"type": "string"},
                    "note": {"type": "string"}
                }
            }
        ]
    }));
    set_constrained_sampling(
        &mut definition,
        ConstrainedSampling::Config(strict_sampling()),
    );
    definition.execute = Arc::new(
        move |(execution, context): (ToolExecution, ExtensionToolContext)| {
            let operations = operations.clone();
            let fallback_resize_options = fallback_resize_options.clone();
            Box::pin(async move {
                let cwd = context.session.cwd()?;
                let home_dir = context.session.home_dir()?;
                let model = context.session.model()?;
                execute_read(
                    &ReadContext {
                        operations: operations.as_ref(),
                        auto_resize_images,
                        fallback_resize_options: fallback_resize_options.as_ref(),
                        model: model.as_deref(),
                        cwd: &cwd,
                        home_dir: &home_dir,
                        signal: execution.signal.as_ref(),
                    },
                    &execution.args,
                )
                .await
            })
        },
    );
    definition
}
