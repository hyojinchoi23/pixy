use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{
    Engine,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use parking_lot::Mutex;
use pixy_agent::types::{AgentToolCallOutcome, AgentToolResult, ToolExecution};
use pixy_ai::types::{
    AnyModel, AssistantImages, ClassifierContext, ClassifierOptions, ClassifierResult,
    ImageContent, ImagesContext, ImagesOptions, InputContent, ModelType, OneShotStopReason,
    TextContent, Usage,
};
use pixy_codemode::{
    AbortController, AbortSignal, CodemodeCallStatus, CodemodeErrorKind, CodemodeExecuteOptions,
    CodemodeOutputItem, CodemodeRepl, CodemodeResult, CodemodeSandbox, CodemodeSandboxBaseOptions,
    CodemodeSandboxOptions, CodemodeTool, CodemodeToolContext, RenderSignatureOptions,
    parse_codemode_source, render_tool_sample, to_codemode_identifier,
};
use pixy_identity::{TEMP_CODEMODE_PREFIX, product_env::ProductEnv};
use serde_json::{Map, Value, json};
use tokio::{
    sync::{Semaphore, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use crate::{
    core::{
        extensions::{ExecuteToolOptions, ExtensionToolContext, ToolNamespace},
        mcp_servers::is_mcp_tool_name,
        session_environment::SessionEnvironment,
        session_manager::SessionEntry,
        settings_schema::ToolMode,
        tools::{is_command_shell_tool, truncate::DEFAULT_MAX_BYTES},
    },
    extensions::tool_search::tool::{
        Bm25Ranker, DEFAULT_TOOL_SEARCH_LIMIT, ToolRanker, create_tool_search_document,
    },
    utils::{
        output_files::write_output_file,
        platform::{HostPlatform, temp_dir},
    },
};

use super::tool::{
    CODEMODE_STORE_ENTRY_TYPE, CodemodeNestedCall, CodemodeNestedCallStatus,
    CodemodeStoreEntryData, CodemodeToolDetails, CodemodeToolOptions, CodemodeToolSpec,
    is_script_callable, to_codemode_declaration,
};

pub type CodemodeEnv = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

const ARGS_PREVIEW_CHARS: usize = 200;
const ERROR_PREVIEW_CHARS: usize = 500;
const CODEMODE_MEMORY_LIMIT_BYTES: usize = 256 * 1024 * 1024;
const DEFAULT_MAX_CODEMODE_WORKERS: usize = 2;
const CODEMODE_WORKER_WAIT_MS: u64 = 60_000;
const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 10_000;
const CHARS_PER_TOKEN: usize = 4;

pub fn parse_max_workers(value: Option<&str>) -> usize {
    let Some(value) = value else {
        return DEFAULT_MAX_CODEMODE_WORKERS;
    };
    match crate::utils::text::trim_js(value).parse::<f64>() {
        Ok(number) if number.fract() == 0.0 && number > 0.0 && number <= usize::MAX as f64 => {
            number as usize
        }
        _ => DEFAULT_MAX_CODEMODE_WORKERS,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Reserved,
    Aborted,
    Timeout,
}

#[derive(Default)]
struct LimiterState {
    active: usize,
    max: usize,
    next_id: u64,
    waiters: VecDeque<(u64, oneshot::Sender<()>)>,
}

impl LimiterState {
    fn admit(&mut self) {
        while self.active < self.max.max(1) {
            let Some((_, grant)) = self.waiters.pop_front() else {
                break;
            };
            self.active += 1;
            if grant.send(()).is_err() {
                self.active -= 1;
            }
        }
    }
}

struct Waiting<'a> {
    limiter: &'a CodemodeWorkerLimiter,
    id: u64,
    granted: oneshot::Receiver<()>,
    settled: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let mut state = self.limiter.state.lock();
        if let Some(position) = state
            .waiters
            .iter()
            .position(|(waiter, _)| *waiter == self.id)
        {
            state.waiters.remove(position);
        } else if self.granted.try_recv().is_ok() {
            state.active = state.active.saturating_sub(1);
            state.admit();
        }
    }
}

#[derive(Default)]
pub struct CodemodeWorkerLimiter {
    state: Mutex<LimiterState>,
}

impl CodemodeWorkerLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active(&self) -> usize {
        self.state.lock().active
    }

    pub async fn reserve(
        &self,
        signal: Option<&CancellationToken>,
        timeout: Duration,
        max: usize,
    ) -> Admission {
        if signal.is_some_and(CancellationToken::is_cancelled) {
            return Admission::Aborted;
        }
        let (grant, granted) = oneshot::channel();
        let id = {
            let mut state = self.state.lock();
            state.max = max;
            state.next_id += 1;
            let id = state.next_id;
            state.waiters.push_back((id, grant));
            state.admit();
            id
        };
        let mut waiting = Waiting {
            limiter: self,
            id,
            granted,
            settled: false,
        };
        let aborted = async {
            match signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let outcome = tokio::select! {
            _ = &mut waiting.granted => Admission::Reserved,
            () = aborted => Admission::Aborted,
            () = tokio::time::sleep(timeout) => Admission::Timeout,
        };
        waiting.settled = true;
        if outcome == Admission::Reserved {
            return outcome;
        }
        let mut state = self.state.lock();
        match state.waiters.iter().position(|(waiter, _)| *waiter == id) {
            Some(position) => {
                state.waiters.remove(position);
                outcome
            }
            None => Admission::Reserved,
        }
    }

    pub fn release(&self) {
        let mut state = self.state.lock();
        state.active = state.active.saturating_sub(1);
        state.admit();
    }
}

fn slice_head(text: &str, max_units: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > max_units {
            return &text[..index];
        }
    }
    text
}

fn slice_tail(text: &str, max_units: usize) -> &str {
    if max_units == 0 {
        return "";
    }
    let mut units = 0;
    for (index, character) in text.char_indices().rev() {
        units += character.len_utf16();
        if units > max_units {
            return &text[index + character.len_utf8()..];
        }
    }
    text
}

fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn slice_head_bytes(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn slice_tail_bytes(text: &str, max_bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if utf16_len(text) > max_chars {
        format!("{}...", slice_head(text, max_chars - 3))
    } else {
        text.to_owned()
    }
}

fn preview_args(args: &Option<Value>) -> String {
    match args {
        None => String::new(),
        Some(args) => truncate_text(
            &crate::utils::json::stringify_compact(args).unwrap_or_default(),
            ARGS_PREVIEW_CHARS,
        ),
    }
}

fn text_of(result: &AgentToolResult) -> String {
    result
        .content
        .iter()
        .flatten()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.as_str()),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn text_block(text: impl Into<String>) -> InputContent {
    InputContent::Text(TextContent {
        text: text.into(),
        text_signature: None,
    })
}

fn store_entry_data(data: &Value) -> Option<(&Map<String, Value>, Vec<&str>)> {
    let object = data.as_object()?;
    let set = object.get("set")?.as_object()?;
    let deleted = object.get("delete")?.as_array()?;
    let keys: Option<Vec<&str>> = deleted.iter().map(Value::as_str).collect();
    Some((set, keys?))
}

pub fn read_codemode_store(branch: &[SessionEntry]) -> Map<String, Value> {
    let mut store: Map<String, Value> = Map::new();
    for entry in branch {
        if entry.get("type").and_then(Value::as_str) != Some("custom")
            || entry.get("customType").and_then(Value::as_str) != Some(CODEMODE_STORE_ENTRY_TYPE)
        {
            continue;
        }
        let Some((set, deleted)) = entry.get("data").and_then(store_entry_data) else {
            continue;
        };
        for key in deleted {
            store.shift_remove(key);
        }
        for (key, value) in set {
            store.insert(key.clone(), value.clone());
        }
    }
    store
}

fn image_block(value: &Value) -> Option<(&str, &str)> {
    (value.get("type").and_then(Value::as_str) == Some("image"))
        .then(|| {
            Some((
                value.get("data")?.as_str()?,
                value.get("mimeType")?.as_str()?,
            ))
        })
        .flatten()
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => crate::utils::json::stringify_compact(other).unwrap_or_default(),
    }
}

pub(crate) enum McpOutput<'a> {
    Text(&'a str),
    Json(&'a Value),
}

impl<'a> McpOutput<'a> {
    pub(crate) fn select(result: &'a Value) -> Option<Self> {
        let content = result.get("content")?;
        let blocks = content.as_array()?;
        if let Some(structured) = result.get("structuredContent") {
            return Some(Self::Json(structured));
        }
        if let [block] = blocks.as_slice()
            && block.get("type").and_then(Value::as_str) == Some("text")
            && block.get("annotations").is_none_or(Value::is_null)
            && let Some(text) = block.get("text").and_then(Value::as_str)
        {
            return Some(Self::Text(text));
        }
        Some(Self::Json(content))
    }

    pub(crate) fn render(&self, pretty: bool) -> Result<String, serde_json::Error> {
        match self {
            Self::Text(text) => Ok((*text).to_owned()),
            Self::Json(value) if pretty => serde_json::to_string_pretty(value),
            Self::Json(value) => serde_json::to_string(value),
        }
    }
}

fn render_shown_mcp_result(text: &str) -> Option<String> {
    if !text.starts_with('{') {
        return None;
    }
    let value: Value = serde_json::from_str(text).ok()?;
    let blocks = value.get("content")?.as_array()?;
    if !blocks
        .iter()
        .all(|block| block.get("type").is_some_and(Value::is_string))
    {
        return None;
    }
    McpOutput::select(&value)?.render(false).ok()
}

fn format_output(output: &[CodemodeOutputItem]) -> Vec<InputContent> {
    let total = output
        .iter()
        .filter(|item| matches!(item, CodemodeOutputItem::Text { console: false, .. }))
        .count();
    let mut items = Vec::new();
    let mut console_lines: Vec<&str> = Vec::new();
    let mut index = 0;
    for item in output {
        match item {
            CodemodeOutputItem::Image { data, mime_type } => {
                items.push(InputContent::Image(ImageContent {
                    data: data.clone(),
                    mime_type: mime_type.clone(),
                }));
            }
            CodemodeOutputItem::Text {
                text,
                console: true,
            } => console_lines.push(text),
            CodemodeOutputItem::Text { text, .. } => {
                index += 1;
                items.push(text_block(if total > 1 {
                    format!("==> text {index}/{total} <==\n{text}")
                } else {
                    text.clone()
                }));
            }
        }
    }
    if !console_lines.is_empty() {
        items.push(text_block(format!(
            "<console_output>\n{}\n</console_output>",
            console_lines.join("\n")
        )));
    }
    items
}

fn flush_text(joined: &mut Vec<InputContent>, parts: &mut Vec<String>, last_part: &mut String) {
    if !parts.is_empty() {
        joined.push(text_block(parts.concat()));
    }
    parts.clear();
    last_part.clear();
}

fn join_adjacent_text(items: Vec<InputContent>) -> Vec<InputContent> {
    let mut joined = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut last_part = String::new();
    for item in items {
        match item {
            InputContent::Text(text) => {
                if !last_part.is_empty() && !last_part.ends_with('\n') {
                    parts.push("\n".to_owned());
                    last_part = "\n".to_owned();
                }
                if !text.text.is_empty() {
                    last_part.clone_from(&text.text);
                }
                parts.push(text.text);
            }
            image => {
                flush_text(&mut joined, &mut parts, &mut last_part);
                joined.push(image);
            }
        }
    }
    flush_text(&mut joined, &mut parts, &mut last_part);
    joined
}

fn status_name(status: CodemodeNestedCallStatus) -> &'static str {
    match status {
        CodemodeNestedCallStatus::Running => "running",
        CodemodeNestedCallStatus::Ok => "ok",
        CodemodeNestedCallStatus::Error => "error",
        CodemodeNestedCallStatus::Cancelled => "cancelled",
    }
}

fn format_call_summary(calls: &[CodemodeNestedCall]) -> String {
    if calls.is_empty() {
        return "No tool calls were made.".to_owned();
    }
    format!(
        "Tool calls made before the failure (they are not undone): {}",
        calls
            .iter()
            .map(|call| format!("{} ({})", call.name, status_name(call.status)))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn format_error(error: &pixy_codemode::CodemodeError) -> String {
    match error.kind {
        CodemodeErrorKind::Script => error.stack.clone().unwrap_or_else(|| {
            format!(
                "{}: {}",
                error.name.as_deref().unwrap_or("Error"),
                error.message
            )
        }),
        CodemodeErrorKind::Timeout => format!("Script timed out: {}", error.message),
        CodemodeErrorKind::Aborted => format!("Script aborted: {}", error.message),
        CodemodeErrorKind::Sandbox => format!("Script sandbox failed: {}", error.message),
    }
}

fn image_extension(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "image/gif" => Some(".gif"),
        "image/webp" => Some(".webp"),
        _ => None,
    }
}

async fn save_images(items: Vec<InputContent>, temp_dir: &Path) -> Vec<InputContent> {
    let decoder = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut result = Vec::new();
    for item in items {
        let InputContent::Image(image) = &item else {
            result.push(item);
            continue;
        };
        let label = match labels.get(&image.data) {
            Some(label) => label.clone(),
            None => {
                let bytes = decoder.decode(&image.data).unwrap_or_default();
                let kind = format!("{}, {}", image.mime_type, format_size(bytes.len()));
                let label = match image_extension(&image.mime_type) {
                    None => format!(
                        "[Image ({kind}) could not be saved: No file extension for image type {}]",
                        image.mime_type
                    ),
                    Some(extension) => {
                        match write_output_file(temp_dir, TEMP_CODEMODE_PREFIX, extension, &bytes)
                            .await
                        {
                            Ok(path) => format!("[Image saved to {} ({kind})]", path.display()),
                            Err(error) => format!("[Image ({kind}) could not be saved: {error}]"),
                        }
                    }
                };
                labels.insert(image.data.clone(), label.clone());
                label
            }
        };
        result.push(text_block(label));
        result.push(item);
    }
    result
}

async fn truncate_output(
    items: Vec<InputContent>,
    max_tokens: u64,
    byte_cap: Option<usize>,
    temp_dir: &Path,
) -> (Vec<InputContent>, Option<String>) {
    let texts: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            InputContent::Text(text) => Some(text.text.as_str()),
            InputContent::Image(_) => None,
        })
        .collect();
    let combined = texts.join("\n");
    let budget = (max_tokens as usize).saturating_mul(CHARS_PER_TOKEN);
    let combined_length = utf16_len(&combined);
    let over_bytes = byte_cap.filter(|cap| combined.len() > *cap);
    if texts.is_empty() || (combined_length <= budget && over_bytes.is_none()) {
        return (items, None);
    }
    let head_chars = budget / 2;
    let mut head = slice_head(&combined, head_chars);
    let mut tail = slice_tail(&combined, budget - head_chars);
    if let Some(cap) = byte_cap.filter(|cap| head.len() + tail.len() > *cap) {
        head = slice_head_bytes(&combined, cap / 2);
        tail = slice_tail_bytes(&combined, cap - cap / 2);
    }
    let removed = combined_length - utf16_len(head) - utf16_len(tail);
    let mut text = format!(
        "Warning: truncated output (original token count: {})\nTotal output lines: {}\n\n{head}…{} tokens truncated…{tail}",
        combined_length.div_ceil(CHARS_PER_TOKEN),
        combined.split('\n').count(),
        removed.div_ceil(CHARS_PER_TOKEN),
    );
    let full_output_path = match write_output_file(
        temp_dir,
        TEMP_CODEMODE_PREFIX,
        ".txt",
        combined.as_bytes(),
    )
    .await
    {
        Ok(path) => {
            text.push_str(&format!(
                "\n\n[Full output: {} (read with offset/limit)]",
                path.display()
            ));
            Some(path.display().to_string())
        }
        Err(error) => {
            text.push_str(&format!("\n\n[Could not save the full output: {error}]"));
            None
        }
    };
    let mut truncated = vec![text_block(text)];
    truncated.extend(
        items
            .into_iter()
            .filter(|item| matches!(item, InputContent::Image(_))),
    );
    (truncated, full_output_path)
}

fn to_script_value(
    spec: &CodemodeToolSpec,
    outcome: &AgentToolCallOutcome,
    builtin_read: bool,
) -> Result<Option<Value>, String> {
    let result = &outcome.result;
    let use_model_text = builtin_read
        && !outcome.is_error
        && !result
            .content
            .iter()
            .flatten()
            .any(|block| matches!(block, InputContent::Image(_)));
    if spec.output_schema.is_some()
        && !use_model_text
        && let Some(structured) = &result.structured_content
    {
        return Ok(Some(structured.clone()));
    }
    let text = text_of(result);
    if outcome.is_error {
        return Err(if text.is_empty() {
            format!("Tool \"{}\" failed", spec.name)
        } else {
            text
        });
    }
    Ok(Some(Value::String(text)))
}

struct TaskGuard(JoinHandle<()>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn token_from(signal: &AbortSignal) -> (CancellationToken, TaskGuard) {
    let token = CancellationToken::new();
    let linked = token.clone();
    let signal = signal.clone();
    let watcher = tokio::spawn(async move {
        signal.cancelled().await;
        linked.cancel();
    });
    (token, TaskGuard(watcher))
}

fn snapshot(
    calls: &Mutex<Vec<CodemodeNestedCall>>,
    full_output_path: Option<String>,
    lean_result: bool,
    surfaced_failures: bool,
) -> Value {
    let details = CodemodeToolDetails {
        calls: calls.lock().clone(),
        full_output_path,
        lean_result,
        surfaced_failures,
    };
    serde_json::to_value(details).unwrap_or(Value::Null)
}

fn is_namespace_name(namespace: &ToolNamespace, query: &str) -> bool {
    let query_id = to_codemode_identifier(query);
    std::iter::once(&namespace.name)
        .chain(&namespace.aliases)
        .any(|name| name == query || to_codemode_identifier(name) == query_id)
}

fn spread_args(args: &Option<Value>) -> Vec<Value> {
    match args {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

fn create_discovery_globals(
    tools: Arc<Vec<CodemodeToolSpec>>,
    samples: Arc<HashMap<String, String>>,
    options: &CodemodeToolOptions,
) -> Vec<CodemodeTool> {
    let namespace_getter = options.get_tool_namespace.clone();
    let search = {
        let tools = tools.clone();
        let samples = samples.clone();
        let namespace_getter = namespace_getter.clone();
        CodemodeTool::sync("searchTools", move |args| {
            let args = spread_args(&args);
            let Some(Value::String(query)) = args.first() else {
                return Err("searchTools() expects a query string".to_owned());
            };
            let search_options = args.get(1).and_then(Value::as_object);
            let limit = match search_options.and_then(|options| options.get("limit")) {
                None | Some(Value::Null) => DEFAULT_TOOL_SEARCH_LIMIT,
                Some(value) => match value.as_f64() {
                    Some(number) if number.fract() == 0.0 && number > 0.0 => number as usize,
                    _ => return Err("searchTools() limit must be a positive integer".to_owned()),
                },
            };
            let namespace = match search_options.and_then(|options| options.get("namespace")) {
                None | Some(Value::Null) => None,
                Some(Value::String(namespace)) => Some(namespace.clone()),
                Some(_) => return Err("searchTools() namespace must be a string".to_owned()),
            };
            let documents: Vec<_> = tools
                .iter()
                .filter_map(|tool| {
                    let tool_namespace = namespace_getter.as_ref().and_then(|get| get(&tool.name));
                    if let Some(namespace) = namespace.as_deref().filter(|name| !name.is_empty())
                        && !tool_namespace
                            .as_ref()
                            .is_some_and(|found| is_namespace_name(found, namespace))
                    {
                        return None;
                    }
                    Some(create_tool_search_document(
                        &tool.name,
                        &tool.description,
                        &tool.parameters,
                        tool_namespace.as_ref(),
                    ))
                })
                .collect();
            let matches = Bm25Ranker::default().rank(query, &documents, limit);
            Ok(Some(Value::Array(
                matches
                    .iter()
                    .map(|found| {
                        json!({
                            "name": to_codemode_identifier(&found.name),
                            "description": samples.get(&found.name).cloned().unwrap_or_default(),
                        })
                    })
                    .collect(),
            )))
        })
        .with_spread(true)
    };
    let describe_tool = {
        let tools = tools.clone();
        let samples = samples.clone();
        CodemodeTool::sync("describeTool", move |args| {
            let args = spread_args(&args);
            let Some(Value::String(name)) = args.first() else {
                return Err("describeTool() expects a tool name".to_owned());
            };
            let tool = tools
                .iter()
                .find(|tool| &tool.name == name || &to_codemode_identifier(&tool.name) == name);
            Ok(tool.and_then(|tool| samples.get(&tool.name).cloned().map(Value::String)))
        })
        .with_spread(true)
    };
    let describe_namespace = {
        let tools = tools.clone();
        CodemodeTool::sync("describeNamespace", move |args| {
            let args = spread_args(&args);
            let Some(Value::String(name)) = args.first() else {
                return Err("describeNamespace() expects a namespace name".to_owned());
            };
            let mut namespace: Option<ToolNamespace> = None;
            let mut names: Vec<String> = Vec::new();
            for tool in tools.iter() {
                let Some(tool_namespace) =
                    namespace_getter.as_ref().and_then(|get| get(&tool.name))
                else {
                    continue;
                };
                if !is_namespace_name(&tool_namespace, name) {
                    continue;
                }
                namespace.get_or_insert(tool_namespace);
                names.push(to_codemode_identifier(&tool.name));
            }
            let Some(namespace) = namespace else {
                return Ok(None);
            };
            let mut described = Map::new();
            described.insert("name".to_owned(), Value::String(namespace.name.clone()));
            if let Some(description) = namespace
                .description
                .as_ref()
                .filter(|text| !text.is_empty())
            {
                described.insert("description".to_owned(), Value::String(description.clone()));
            }
            if let Some(instructions) = namespace
                .instructions
                .as_ref()
                .filter(|text| !text.is_empty())
            {
                described.insert(
                    "instructions".to_owned(),
                    Value::String(instructions.clone()),
                );
            }
            described.insert(
                "tools".to_owned(),
                Value::Array(names.into_iter().map(Value::String).collect()),
            );
            Ok(Some(Value::Object(described)))
        })
        .with_spread(true)
    };
    vec![search, describe_tool, describe_namespace]
}

const MAX_CONCURRENT_MODEL_CALLS: usize = 4;
const MODEL_TYPES: [ModelType; 3] = [ModelType::Chat, ModelType::Image, ModelType::Classifier];
const CLASSIFIER_CONTEXT_SHAPE: &str = r#"{ state: { ... }, images?: [{ type: "image", data: <base64>, mimeType }], questions: { <id>: { type: "choice", instructions, criteria: { <label>: <meaning> } } | { type: "score", instructions, criteria: [<lowest level>, ..., <highest level>] } | { type: "bool", instructions, criteria: { true: <meaning>, false: <meaning> } } } }"#;
const IMAGES_OPTION_KEYS: [&str; 2] = ["aspectRatio", "size"];

fn model_type_name(model_type: ModelType) -> &'static str {
    match model_type {
        ModelType::Chat => "chat",
        ModelType::Image => "image",
        ModelType::Classifier => "classifier",
    }
}

fn json_text(value: Option<&Value>) -> String {
    value.map_or_else(
        || "undefined".to_owned(),
        |value| crate::utils::json::stringify_compact(value).unwrap_or_default(),
    )
}

fn with_article(word: &str) -> String {
    let article = if word.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {word}")
}

fn describe_value(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::Array(items)) if items.is_empty() => "an empty array".to_owned(),
        Some(Value::Array(_)) => "an array".to_owned(),
        Some(Value::Object(object)) if object.is_empty() => "{}".to_owned(),
        Some(Value::Object(object)) => format!(
            "{{ {}{} }}",
            object
                .keys()
                .take(6)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            if object.len() > 6 { ", ..." } else { "" }
        ),
        Some(Value::String(_)) => "a string".to_owned(),
        Some(Value::Number(_)) => "a number".to_owned(),
        Some(Value::Bool(_)) => "a boolean".to_owned(),
    }
}

fn plain_object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn all_strings<'a>(values: impl ExactSizeIterator<Item = &'a Value>) -> bool {
    let mut values = values;
    values.len() > 0 && values.all(Value::is_string)
}

fn to_model_type(value: Option<&Value>) -> Result<ModelType, String> {
    MODEL_TYPES
        .into_iter()
        .find(|model_type| value.and_then(Value::as_str) == Some(model_type_name(*model_type)))
        .ok_or_else(|| {
            format!(
                "Unknown model type {}. Use \"chat\", \"image\", or \"classifier\".",
                json_text(value)
            )
        })
}

fn to_provider(value: Option<&Value>) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(provider)) => Ok(Some(provider.clone())),
        Some(_) => Err("provider must be a string".to_owned()),
    }
}

fn to_model_info(model: &AnyModel) -> Value {
    let mut info = model.to_value();
    if let Value::Object(object) = &mut info {
        object.shift_remove("headers");
    }
    info
}

fn check_classifier_context(
    context: Option<&Value>,
    docs_path: &str,
) -> Result<ClassifierContext, String> {
    let fail = |problem: String| {
        format!(
            "models.classify() {problem}. Expected context: {CLASSIFIER_CONTEXT_SHAPE}. See \"Classify\" in {docs_path}."
        )
    };
    let Some(fields) = plain_object(context) else {
        return Err(fail(format!(
            "expects a context object as its second argument, got {}",
            describe_value(context)
        )));
    };
    let state = fields.get("state");
    if plain_object(state).is_none() {
        return Err(fail(format!(
            "context.state must be an object, got {}",
            describe_value(state)
        )));
    }
    if let Some(images) = fields.get("images") {
        let Value::Array(images) = images else {
            return Err(fail(format!(
                "context.images must be an array, got {}",
                describe_value(Some(images))
            )));
        };
        for (index, image) in images.iter().enumerate() {
            let block = image.as_object();
            let is_image = block.is_some_and(|block| {
                block.get("type").and_then(Value::as_str) == Some("image")
                    && block.get("data").is_some_and(Value::is_string)
                    && block.get("mimeType").is_some_and(Value::is_string)
            });
            if !is_image {
                return Err(fail(format!(
                    "context.images[{index}] must be an image block, got {}",
                    describe_value(Some(image))
                )));
            }
        }
    }
    let questions = fields.get("questions");
    let Some(question_map) = plain_object(questions).filter(|map| !map.is_empty()) else {
        return Err(fail(format!(
            "context.questions must map question IDs to questions, got {}",
            describe_value(questions)
        )));
    };
    for (id, question) in question_map {
        let at = format!("context.questions.{id}");
        let Some(question_fields) = question.as_object() else {
            return Err(fail(format!(
                "{at} must be a question object, got {}",
                describe_value(Some(question))
            )));
        };
        let kind = question_fields.get("type");
        let criteria = question_fields.get("criteria");
        if !question_fields
            .get("instructions")
            .is_some_and(Value::is_string)
        {
            return Err(fail(format!("{at}.instructions must be a string")));
        }
        match kind.and_then(Value::as_str) {
            Some("choice") => {
                if !plain_object(criteria).is_some_and(|map| all_strings(map.values())) {
                    return Err(fail(format!(
                        "{at} is a \"choice\" question, so criteria must map each label to its meaning"
                    )));
                }
            }
            Some("score") => {
                if !criteria
                    .and_then(Value::as_array)
                    .is_some_and(|levels| all_strings(levels.iter()))
                {
                    return Err(fail(format!(
                        "{at} is a \"score\" question, so criteria must list the levels as strings, lowest first"
                    )));
                }
            }
            Some("bool") => {
                let labels = criteria.and_then(Value::as_object);
                let is_label = |name: &str| {
                    labels
                        .and_then(|labels| labels.get(name))
                        .is_some_and(Value::is_string)
                };
                if !is_label("true") || !is_label("false") {
                    return Err(fail(format!(
                        "{at} is a \"bool\" question, so criteria must be {{ true: string, false: string }}"
                    )));
                }
            }
            _ => {
                return Err(fail(format!(
                    "{at}.type must be \"choice\", \"score\", or \"bool\", got {}",
                    json_text(kind)
                )));
            }
        }
    }
    serde_json::from_value(Value::Object(fields.clone()))
        .map_err(|error| fail(format!("is not a valid context ({error})")))
}

fn check_images_context(context: Option<&Value>, docs_path: &str) -> Result<ImagesContext, String> {
    let fail = |problem: String| {
        format!(
            "models.generateImages() {problem}. Expected context: {{ input: [{{ type: \"text\", text: <prompt> }}, ...optional {{ type: \"image\", data: <base64>, mimeType }} references] }}. See \"Generate images\" in {docs_path}."
        )
    };
    let Some(fields) = plain_object(context) else {
        return Err(fail(format!(
            "expects a context object as its second argument, got {}",
            describe_value(context)
        )));
    };
    let input = fields.get("input");
    let Some(blocks) = input
        .and_then(Value::as_array)
        .filter(|blocks| !blocks.is_empty())
    else {
        return Err(fail(format!(
            "context.input must be a non-empty array of blocks, got {}",
            describe_value(input)
        )));
    };
    for (index, block) in blocks.iter().enumerate() {
        let fields = block.as_object();
        let field_is_string = |name: &str| {
            fields
                .and_then(|fields| fields.get(name))
                .is_some_and(Value::is_string)
        };
        let valid = match fields
            .and_then(|fields| fields.get("type"))
            .and_then(Value::as_str)
        {
            Some("text") => field_is_string("text"),
            Some("image") => field_is_string("data") && field_is_string("mimeType"),
            _ => false,
        };
        if !valid {
            return Err(fail(format!(
                "context.input[{index}] must be a text or image block, got {}",
                describe_value(Some(block))
            )));
        }
    }
    serde_json::from_value(Value::Object(fields.clone()))
        .map_err(|error| fail(format!("is not a valid context ({error})")))
}

fn check_images_options(
    options: Option<&Value>,
    docs_path: &str,
) -> Result<(Option<String>, Option<String>), String> {
    if matches!(options, None | Some(Value::Null)) {
        return Ok((None, None));
    }
    let fail = |problem: String| {
        format!(
            "models.generateImages() {problem}. Expected options: {{ aspectRatio?, size? }}. See \"Generate images\" in {docs_path}."
        )
    };
    let Some(record) = plain_object(options) else {
        return Err(fail(format!(
            "expects an options object as its third argument, got {}",
            describe_value(options)
        )));
    };
    if let Some(unknown) = record
        .keys()
        .find(|key| !IMAGES_OPTION_KEYS.contains(&key.as_str()))
    {
        return Err(fail(format!("does not accept options.{unknown}")));
    }
    let read = |name: &str| -> Result<Option<String>, String> {
        match record.get(name) {
            None => Ok(None),
            Some(Value::String(text)) if !crate::utils::text::trim_js(text).is_empty() => {
                Ok(Some(crate::utils::text::trim_js(text).to_owned()))
            }
            Some(other) => Err(fail(format!(
                "options.{name} must be a non-empty string, got {}",
                describe_value(Some(other))
            ))),
        }
    };
    let aspect_ratio = read("aspectRatio")?;
    let size = read("size")?;
    Ok((aspect_ratio, size))
}

trait ModelCallResult {
    fn stop_reason(&self) -> OneShotStopReason;
    fn error_message(&self) -> Option<&str>;
    fn usage(&self) -> Option<&Usage>;
}

impl ModelCallResult for ClassifierResult {
    fn stop_reason(&self) -> OneShotStopReason {
        self.stop_reason
    }
    fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }
    fn usage(&self) -> Option<&Usage> {
        self.usage.as_ref()
    }
}

impl ModelCallResult for AssistantImages {
    fn stop_reason(&self) -> OneShotStopReason {
        self.stop_reason
    }
    fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }
    fn usage(&self) -> Option<&Usage> {
        self.usage.as_ref()
    }
}

#[derive(Clone)]
struct ModelGlobals {
    ctx: ExtensionToolContext,
    tool_call_id: String,
    session_id: Option<String>,
    docs_path: String,
    calls: Arc<Mutex<Vec<CodemodeNestedCall>>>,
    publish: Arc<dyn Fn() + Send + Sync>,
    usage: Arc<Mutex<Option<Usage>>>,
    generated_images: Arc<AtomicUsize>,
    limit: Arc<Semaphore>,
    call_count: Arc<AtomicUsize>,
}

impl ModelGlobals {
    fn registry<T>(
        &self,
        read: impl FnOnce(&mut crate::core::model_registry::ModelRegistry<'_>) -> T,
    ) -> Result<T, String> {
        self.ctx.session.with_model_registry(read)
    }

    fn resolve(
        &self,
        name: &str,
        model_type: ModelType,
        model: Option<&Value>,
    ) -> Result<AnyModel, String> {
        let type_name = model_type_name(model_type);
        let list_hint = format!(
            "List the {type_name} models you can use with models.getAvailableOfType(\"{type_name}\")."
        );
        let given = plain_object(model);
        let field = |key: &str| {
            given
                .and_then(|given| given.get(key))
                .and_then(Value::as_str)
        };
        let (Some(provider), Some(id)) = (field("provider"), field("id")) else {
            let undefined_hint = if matches!(model, None | Some(Value::Null)) {
                " models.getModelOfType() returns undefined for an unknown provider or id."
            } else {
                ""
            };
            return Err(format!(
                "{name}() expects {} model as its first argument, got {}.{undefined_hint} {list_hint}",
                with_article(type_name),
                describe_value(model)
            ));
        };
        if let Some(resolved) =
            self.registry(|registry| registry.get_model_of_type(model_type, provider, id))?
        {
            return Ok(resolved);
        }
        let actual_type = MODEL_TYPES.into_iter().find(|other| {
            *other != model_type
                && self
                    .registry(|registry| registry.get_model_of_type(*other, provider, id))
                    .ok()
                    .flatten()
                    .is_some()
        });
        let reference = format!("{provider}/{id}");
        Err(match actual_type {
            Some(actual) => format!(
                "\"{reference}\" is {} model, not {} model. {list_hint}",
                with_article(model_type_name(actual)),
                with_article(type_name)
            ),
            None => format!("Unknown {type_name} model \"{reference}\". {list_hint}"),
        })
    }

    fn begin(&self, name: &str, model: &AnyModel) -> usize {
        let number = self.call_count.fetch_add(1, Ordering::SeqCst) + 1;
        let index = {
            let mut calls = self.calls.lock();
            calls.push(CodemodeNestedCall {
                id: format!("{}/{name}/{number}", self.tool_call_id),
                name: name.to_owned(),
                args: format!("{}/{}", model.provider(), model.id()),
                status: CodemodeNestedCallStatus::Running,
                duration_ms: None,
                error: None,
                cost: None,
            });
            calls.len() - 1
        };
        (self.publish)();
        index
    }

    fn finish(&self, index: usize, started_at: Instant, result: &impl ModelCallResult) {
        {
            let mut calls = self.calls.lock();
            let record = &mut calls[index];
            record.duration_ms = Some(started_at.elapsed().as_secs_f64() * 1000.0);
            record.status = match result.stop_reason() {
                OneShotStopReason::Stop => CodemodeNestedCallStatus::Ok,
                OneShotStopReason::Aborted => CodemodeNestedCallStatus::Cancelled,
                OneShotStopReason::Error => CodemodeNestedCallStatus::Error,
            };
            if let Some(message) = result.error_message().filter(|message| !message.is_empty()) {
                record.error = Some(truncate_text(message, ERROR_PREVIEW_CHARS));
            }
            if let Some(usage) = result.usage() {
                record.cost = Some(usage.cost.total);
                let mut total = self.usage.lock();
                *total = Some(match total.as_ref() {
                    Some(sum) => crate::core::compaction::combine_usage(sum, usage),
                    None => usage.clone(),
                });
            }
        }
        (self.publish)();
    }

    async fn classify(
        &self,
        args: Vec<Value>,
        signal: &AbortSignal,
    ) -> Result<Option<Value>, String> {
        let resolved = self.resolve("models.classify", ModelType::Classifier, args.first())?;
        let AnyModel::Classifier(model) = &resolved else {
            return Err("models.classify() expects a classifier model".to_owned());
        };
        let context = check_classifier_context(args.get(1), &self.docs_path)?;
        let index = self.begin("models.classify", &resolved);
        let started_at = Instant::now();
        let access = self.registry(|registry| registry.one_shot_access(&model.provider))?;
        let (token, _bridge) = token_from(signal);
        let mut options = ClassifierOptions::default();
        options.stream.signal = Some(token);
        options.stream.session_id.clone_from(&self.session_id);
        let _permit = self
            .limit
            .acquire()
            .await
            .map_err(|error| error.to_string())?;
        let result = access.classify(model.clone(), context, options).await;
        self.finish(index, started_at, &result);
        serde_json::to_value(&result)
            .map(Some)
            .map_err(|error| error.to_string())
    }

    async fn generate_images(
        &self,
        args: Vec<Value>,
        signal: &AbortSignal,
    ) -> Result<Option<Value>, String> {
        let resolved = self.resolve("models.generateImages", ModelType::Image, args.first())?;
        let AnyModel::Image(model) = &resolved else {
            return Err("models.generateImages() expects an image model".to_owned());
        };
        let context = check_images_context(args.get(1), &self.docs_path)?;
        let (aspect_ratio, size) = check_images_options(args.get(2), &self.docs_path)?;
        let index = self.begin("models.generateImages", &resolved);
        let started_at = Instant::now();
        let access = self.registry(|registry| registry.one_shot_access(&model.provider))?;
        let (token, _bridge) = token_from(signal);
        let mut options = ImagesOptions {
            aspect_ratio,
            size,
            ..Default::default()
        };
        options.stream.signal = Some(token);
        options.stream.session_id.clone_from(&self.session_id);
        let _permit = self
            .limit
            .acquire()
            .await
            .map_err(|error| error.to_string())?;
        let result = access
            .generate_images(model.clone(), context, options)
            .await;
        self.generated_images.fetch_add(
            result
                .output
                .iter()
                .filter(|block| matches!(block, InputContent::Image(_)))
                .count(),
            Ordering::SeqCst,
        );
        self.finish(index, started_at, &result);
        serde_json::to_value(&result)
            .map(Some)
            .map_err(|error| error.to_string())
    }
}

fn create_model_globals(state: ModelGlobals) -> Vec<CodemodeTool> {
    let get_models_of_type = {
        let state = state.clone();
        CodemodeTool::sync("models.getModelsOfType", move |args| {
            let args = spread_args(&args);
            let model_type = to_model_type(args.first())?;
            let provider = to_provider(args.get(1))?;
            let models = state.registry(|registry| {
                registry.get_models_of_type(model_type, provider.as_deref())
            })?;
            Ok(Some(Value::Array(
                models.iter().map(to_model_info).collect(),
            )))
        })
        .with_spread(true)
    };
    let get_available_of_type = {
        let state = state.clone();
        CodemodeTool::sync("models.getAvailableOfType", move |args| {
            let args = spread_args(&args);
            let model_type = to_model_type(args.first())?;
            let provider = to_provider(args.get(1))?;
            let models = state.registry(|registry| {
                registry.get_available_of_type(model_type, provider.as_deref())
            })?;
            Ok(Some(Value::Array(
                models.iter().map(to_model_info).collect(),
            )))
        })
        .with_spread(true)
    };
    let get_model_of_type = {
        let state = state.clone();
        CodemodeTool::sync("models.getModelOfType", move |args| {
            let args = spread_args(&args);
            let (Some(Value::String(provider)), Some(Value::String(id))) = (args.get(1), args.get(2))
            else {
                return Err(format!(
                    "models.getModelOfType(type, provider, id) expects three strings, got ({}). The provider and the id are separate arguments, for example models.getModelOfType(\"classifier\", \"typesafe\", \"jev-latest\").",
                    args.iter()
                        .map(|arg| describe_value(Some(arg)))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            };
            let model_type = to_model_type(args.first())?;
            let model = state.registry(|registry| registry.get_model_of_type(model_type, provider, id))?;
            Ok(model.as_ref().map(to_model_info))
        })
        .with_spread(true)
    };
    let classify = {
        let state = state.clone();
        CodemodeTool::asynchronous("models.classify", move |args, context| {
            let state = state.clone();
            async move { state.classify(spread_args(&args), &context.signal).await }
        })
        .with_spread(true)
    };
    let generate_images =
        CodemodeTool::asynchronous("models.generateImages", move |args, context| {
            let state = state.clone();
            async move {
                state
                    .generate_images(spread_args(&args), &context.signal)
                    .await
            }
        })
        .with_spread(true);
    vec![
        get_models_of_type,
        get_available_of_type,
        get_model_of_type,
        classify,
        generate_images,
    ]
}

fn wall_time(started_at: Instant) -> String {
    format!("{:.1}", started_at.elapsed().as_secs_f64())
}

fn output_temp_dir(ctx: Option<&ExtensionToolContext>, options: &CodemodeToolOptions) -> PathBuf {
    let environment = match ctx.and_then(|ctx| ctx.session.environment().ok()) {
        Some(environment) => environment,
        None => {
            let env = options.env.clone();
            SessionEnvironment::new(PathBuf::new(), PathBuf::new(), move |name| {
                env.as_ref().and_then(|env| env(name))
            })
        }
    };
    temp_dir(HostPlatform::current(), &environment)
}

fn max_workers(ctx: Option<&ExtensionToolContext>, options: &CodemodeToolOptions) -> usize {
    let value = match ctx {
        Some(ctx) => ctx
            .session
            .environment()
            .ok()
            .and_then(|environment| environment.product_env().codemode_max_workers()),
        None => {
            ProductEnv::from_lookup(|name: &str| options.env.as_ref().and_then(|env| env(name)))
                .codemode_max_workers()
        }
    };
    parse_max_workers(value.as_deref())
}

struct NestedToolOutput {
    surface_failures: bool,
    auto_output: bool,
    failures: Mutex<HashMap<usize, String>>,
    first_call_text: Mutex<Option<String>>,
}

impl NestedToolOutput {
    fn record_failure(&self, index: usize, name: &str, error: &str) {
        let number = index + 1;
        let fallback = format!("Tool \"{name}\" failed");
        let line = error
            .lines()
            .next()
            .filter(|line| !line.is_empty())
            .unwrap_or(&fallback);
        self.failures
            .lock()
            .entry(index)
            .or_insert_with(|| format!("[tools.{name} #{number} failed: {line}]"));
    }

    fn record_result(
        &self,
        context: &CodemodeToolContext,
        name: &str,
        outcome: &AgentToolCallOutcome,
        value: &Result<Option<Value>, String>,
    ) {
        let Some(index) = context.call_index() else {
            return;
        };
        if self.surface_failures {
            let exit_code = outcome
                .result
                .structured_content
                .as_ref()
                .and_then(|value| value.get("exit_code"))
                .and_then(Value::as_i64);
            if is_command_shell_tool(name)
                && let Some(code) = exit_code.filter(|&code| code != 0)
            {
                let number = index + 1;
                self.failures
                    .lock()
                    .insert(index, format!("[tools.{name} #{number} exited {code}]"));
            } else if outcome.is_error && value.is_ok() {
                let text = text_of(&outcome.result);
                self.record_failure(index, name, &text);
            }
        }
        let shows_image = outcome
            .result
            .content
            .iter()
            .flatten()
            .any(|block| matches!(block, InputContent::Image(_)));
        if self.auto_output && !shows_image {
            let returns_object = matches!(value, Ok(Some(Value::Object(_) | Value::Array(_))));
            if index == 0 || returns_object {
                let selected = if is_mcp_tool_name(name) {
                    outcome
                        .result
                        .structured_content
                        .as_ref()
                        .and_then(McpOutput::select)
                        .and_then(|payload| payload.render(false).ok())
                } else {
                    None
                };
                let text = selected.unwrap_or_else(|| text_of(&outcome.result));
                if index == 0 {
                    *self.first_call_text.lock() = Some(text.clone());
                }
                if returns_object {
                    context.set_return_text(text);
                }
            }
        }
    }

    fn failure_lines(&self, result: &CodemodeResult) -> Vec<String> {
        if !self.surface_failures {
            return Vec::new();
        }
        let failures = self.failures.lock();
        result
            .calls()
            .iter()
            .enumerate()
            .filter(|(_, call)| call.status != CodemodeCallStatus::Cancelled)
            .filter_map(|(index, _)| failures.get(&index).cloned())
            .collect()
    }
}

fn nested_tool(
    tool_call_id: &str,
    spec: CodemodeToolSpec,
    calls: Arc<Mutex<Vec<CodemodeNestedCall>>>,
    publish: Arc<dyn Fn() + Send + Sync>,
    ctx: Option<ExtensionToolContext>,
    builtin_read: bool,
    output: Arc<NestedToolOutput>,
) -> CodemodeTool {
    let tool_call_id = tool_call_id.to_owned();
    let auto_output = output.auto_output;
    let error_output = output.clone();
    let name = spec.name.clone();
    let tool = CodemodeTool::asynchronous(name.clone(), move |args, context| {
        let calls = calls.clone();
        let publish = publish.clone();
        let ctx = ctx.clone();
        let spec = spec.clone();
        let tool_call_id = tool_call_id.clone();
        let output = output.clone();
        async move {
            let index = {
                let mut calls = calls.lock();
                calls.push(CodemodeNestedCall {
                    id: format!("{tool_call_id}/?"),
                    name: spec.name.clone(),
                    args: preview_args(&args),
                    status: CodemodeNestedCallStatus::Running,
                    duration_ms: None,
                    error: None,
                    cost: None,
                });
                calls.len() - 1
            };
            publish();
            let call_started_at = Instant::now();
            let ctx = ctx.ok_or_else(|| "Tool calls need a session".to_owned())?;
            let (token, _bridge) = token_from(&context.signal);
            let outcome = ctx
                .execute_tool(
                    spec.name.clone(),
                    args.unwrap_or_else(|| Value::Object(Map::new())),
                    ExecuteToolOptions {
                        signal: Some(token),
                        on_update: None,
                    },
                )
                .await?;
            {
                let mut calls = calls.lock();
                let record = &mut calls[index];
                record.id.clone_from(&outcome.tool_call.id);
                record.duration_ms = Some(call_started_at.elapsed().as_secs_f64() * 1000.0);
                if outcome.is_error {
                    record.status = if context.signal.aborted() {
                        CodemodeNestedCallStatus::Cancelled
                    } else {
                        CodemodeNestedCallStatus::Error
                    };
                    let text = text_of(&outcome.result);
                    record.error = Some(truncate_text(
                        &if text.is_empty() {
                            format!("Tool \"{}\" failed", spec.name)
                        } else {
                            text
                        },
                        ERROR_PREVIEW_CHARS,
                    ));
                } else {
                    record.status = CodemodeNestedCallStatus::Ok;
                }
            }
            publish();
            let value = to_script_value(&spec, &outcome, builtin_read);
            output.record_result(&context, &spec.name, &outcome, &value);
            value
        }
    })
    .with_return_text(auto_output);
    if error_output.surface_failures {
        tool.with_error_handler(move |index, error| {
            error_output.record_failure(index, &name, error)
        })
    } else {
        tool
    }
}

const REPL_STATE_LOST: &str = "Earlier JavaScript state was lost.";

#[derive(Default)]
pub struct ReplState {
    runtime: Option<CodemodeRepl>,
    lost: bool,
}

struct ReplCall<'a> {
    state: tokio::sync::MutexGuard<'a, ReplState>,
    runtime: Option<CodemodeRepl>,
}

impl<'a> ReplCall<'a> {
    fn new(mut state: tokio::sync::MutexGuard<'a, ReplState>) -> Self {
        let runtime = Some(state.runtime.take().unwrap_or_default());
        Self { state, runtime }
    }

    fn keep_runtime(&mut self) {
        self.state.runtime = self.runtime.take();
    }

    fn notice(&mut self, content: &mut Vec<InputContent>) {
        if std::mem::take(&mut self.state.lost) {
            content.insert(0, text_block(REPL_STATE_LOST.to_owned()));
        }
    }
}

impl Drop for ReplCall<'_> {
    fn drop(&mut self) {
        if self.runtime.is_some() {
            self.state.lost = true;
        }
    }
}

struct AbortRepl(AbortController);

impl Drop for AbortRepl {
    fn drop(&mut self) {
        self.0.abort(None);
    }
}

struct WorkerReservation<'a> {
    reserved: Arc<AtomicBool>,
    limiter: &'a CodemodeWorkerLimiter,
}

impl Drop for WorkerReservation<'_> {
    fn drop(&mut self) {
        if self.reserved.swap(false, Ordering::SeqCst) {
            self.limiter.release();
        }
    }
}

pub async fn execute_codemode(
    execution: ToolExecution,
    ctx: Option<ExtensionToolContext>,
    options: CodemodeToolOptions,
) -> Result<AgentToolResult, String> {
    let started_at = Instant::now();
    let lean_result = options.experimental_setting_is("/codemode/result", "lean");
    let nested_output = Arc::new(NestedToolOutput {
        surface_failures: options.experimental_setting_is("/codemode/failures", "surface"),
        auto_output: options.experimental_setting_enabled("/codemode/autoOutput"),
        failures: Mutex::default(),
        first_call_text: Mutex::default(),
    });
    let tool_call_id = execution.tool_call_id.clone();
    let mut repl_state = if options.persistent() {
        Some(options.repl.lock().await)
    } else {
        None
    };
    let parsed = execution
        .args
        .get("code")
        .and_then(Value::as_str)
        .ok_or_else(|| "Expected JavaScript source text (non-empty).".to_owned())
        .and_then(|code| parse_codemode_source(code).map_err(|error| error.message().to_owned()))
        .map_err(|error| {
            if let Some(state) = &mut repl_state
                && std::mem::take(&mut state.lost)
            {
                format!("{REPL_STATE_LOST}\n{error}")
            } else {
                error
            }
        })?;
    let mut repl = repl_state.map(ReplCall::new);
    let calls: Arc<Mutex<Vec<CodemodeNestedCall>>> = Arc::default();
    let publish: Arc<dyn Fn() + Send + Sync> = {
        let calls = calls.clone();
        let on_update = execution.on_update.clone();
        Arc::new(move || {
            on_update(AgentToolResult {
                content: Some(Vec::new()),
                details: Some(snapshot(&calls, None, false, false)),
                ..Default::default()
            });
        })
    };
    publish();

    let mode = options.tool_mode();
    let direct = options.direct_tools(mode);
    let declared = match &ctx {
        Some(ctx) if mode == ToolMode::Direct || !direct.is_empty() => ctx.declared_tool_names()?,
        _ => Default::default(),
    };
    let callable: Vec<CodemodeToolSpec> = match &ctx {
        Some(ctx) => ctx
            .tools()
            .unwrap_or_default()
            .into_iter()
            .filter(|tool| {
                let name = &tool.declaration().name;
                is_script_callable(name, mode, declared.contains(name), &direct)
            })
            .map(|tool| CodemodeToolSpec::from(tool.as_ref()))
            .collect(),
        None => Vec::new(),
    };
    let guidelines = options.get_tool_guidelines.as_ref().map(|get| get());
    let no_guidelines: Vec<String> = Vec::new();
    let samples: Arc<HashMap<String, String>> = Arc::new(
        callable
            .iter()
            .map(|spec| {
                let declaration = to_codemode_declaration(
                    spec,
                    guidelines
                        .as_ref()
                        .and_then(|map| map.get(&spec.name))
                        .unwrap_or(&no_guidelines),
                );
                (
                    spec.name.clone(),
                    render_tool_sample(&declaration.view(), &RenderSignatureOptions::default()),
                )
            })
            .collect(),
    );
    let specs = Arc::new(callable);
    let sandbox_tools: Vec<CodemodeTool> = specs
        .iter()
        .map(|spec| {
            nested_tool(
                &tool_call_id,
                spec.clone(),
                calls.clone(),
                publish.clone(),
                ctx.clone(),
                options.is_builtin_read(&spec.name),
                nested_output.clone(),
            )
            .with_description(samples.get(&spec.name).cloned().unwrap_or_default())
        })
        .collect();

    let deadline = parsed
        .options
        .timeout_ms
        .map_or(f64::INFINITY, |ms| ms as f64);
    let wait_started_at = Instant::now();
    let wait = Duration::from_millis(deadline.min(CODEMODE_WORKER_WAIT_MS as f64) as u64);
    let max = max_workers(ctx.as_ref(), &options);
    let temp_dir = output_temp_dir(ctx.as_ref(), &options);
    let admission = options
        .limiter
        .reserve(execution.signal.as_ref(), wait, max)
        .await;
    let waited_ms = wait_started_at.elapsed().as_secs_f64() * 1000.0;
    if admission != Admission::Reserved {
        let error = match admission {
            Admission::Aborted => "Script aborted: Execution aborted".to_owned(),
            _ if deadline <= CODEMODE_WORKER_WAIT_MS as f64 => format!(
                "Script timed out: Execution timed out after {} ms while waiting for a free codemode worker",
                deadline as u64
            ),
            _ => format!(
                "No codemode worker became free within {} seconds. All {max} workers, shared by every session in this process, are held by other scripts. Retry after they finish.",
                CODEMODE_WORKER_WAIT_MS / 1000
            ),
        };
        let mut content = if lean_result {
            vec![text_block(format!(
                "Script failed: {error}\n\nThe script did not start."
            ))]
        } else {
            vec![
                text_block(format!(
                    "Script failed\nWall time {} seconds\nOutput:\n",
                    wall_time(started_at)
                )),
                text_block(format!(
                    "Script error:\n{error}\n\nThe script did not start."
                )),
            ]
        };
        if let Some(repl) = &mut repl {
            repl.notice(&mut content);
        }
        return Ok(AgentToolResult {
            content: Some(content),
            details: Some(snapshot(&calls, None, lean_result, false)),
            is_error: Some(true),
            ..Default::default()
        });
    }
    let reservation = WorkerReservation {
        reserved: Arc::new(AtomicBool::new(true)),
        limiter: &options.limiter,
    };
    let acquire_worker: pixy_codemode::AcquireWorker = {
        let reserved = reservation.reserved.clone();
        let limiter = options.limiter.clone();
        Arc::new(move || {
            if !reserved.swap(false, Ordering::SeqCst) {
                return Err("The script already settled".to_owned());
            }
            let limiter = limiter.clone();
            Ok(Box::new(move || limiter.release()))
        })
    };
    let model_usage: Arc<Mutex<Option<Usage>>> = Arc::default();
    let generated_images = Arc::new(AtomicUsize::new(0));
    let mut globals = create_discovery_globals(specs.clone(), samples.clone(), &options);
    if options.models
        && let Some(ctx) = &ctx
    {
        globals.extend(create_model_globals(ModelGlobals {
            ctx: ctx.clone(),
            tool_call_id: tool_call_id.clone(),
            session_id: ctx
                .session
                .with_session_manager(|manager| manager.get_session_id().to_owned())
                .ok()
                .filter(|id| !id.is_empty()),
            docs_path: options.docs_path().to_owned(),
            calls: calls.clone(),
            publish: publish.clone(),
            usage: model_usage.clone(),
            generated_images: generated_images.clone(),
            limit: Arc::new(Semaphore::new(MAX_CONCURRENT_MODEL_CALLS)),
            call_count: Arc::default(),
        }));
    }
    let base = CodemodeSandboxBaseOptions {
        tools: sandbox_tools,
        globals,
        timeout_ms: Some((deadline - waited_ms).round().max(1.0)),
        memory_limit_bytes: Some(CODEMODE_MEMORY_LIMIT_BYTES),
    };
    let sandbox = match repl.as_ref().and_then(|call| call.runtime.as_ref()) {
        Some(runtime) => runtime.sandbox(base, acquire_worker),
        None => CodemodeSandbox::new(CodemodeSandboxOptions {
            base,
            acquire_worker: Some(acquire_worker),
            on_worker_started: None,
        })
        .map(|sandbox| (*sandbox).clone()),
    };
    let outcome = match sandbox {
        Err(error) => Err(error.message),
        Ok(sandbox) => {
            let store = match &ctx {
                Some(ctx) => ctx
                    .session
                    .with_session_manager(|manager| manager.get_branch(None))
                    .map(|branch| read_codemode_store(&branch))
                    .unwrap_or_default(),
                None => Map::new(),
            };
            let controller = AbortController::new();
            let _abort_on_drop = repl.is_some().then(|| AbortRepl(controller.clone()));
            let _bridge = execution.signal.clone().map(|token| {
                let controller = controller.clone();
                TaskGuard(tokio::spawn(async move {
                    token.cancelled().await;
                    controller.abort(None);
                }))
            });
            let result = sandbox
                .execute(
                    &parsed.code,
                    CodemodeExecuteOptions {
                        signal: Some(controller.signal()),
                        timeout_ms: None,
                        store: Some(store),
                    },
                )
                .await
                .map_err(|error| error.message);
            sandbox.close().await;
            result
        }
    };
    drop(reservation);
    let result: CodemodeResult = outcome?;
    if let Some(repl) = &mut repl
        && result
            .error()
            .is_none_or(|error| error.kind == CodemodeErrorKind::Script)
    {
        repl.keep_runtime();
    }
    for call in calls.lock().iter_mut() {
        if call.status == CodemodeNestedCallStatus::Running {
            call.status = CodemodeNestedCallStatus::Cancelled;
        }
    }

    let mut script_output = result.output().to_vec();
    if nested_output.auto_output {
        for item in &mut script_output {
            if let CodemodeOutputItem::Text { text, .. } = item
                && let Some(selected) = render_shown_mcp_result(text)
            {
                *text = selected;
            }
        }
    }
    if result.is_ok() {
        if let Some(writes) = result.store_writes()
            && (!writes.set.is_empty() || !writes.delete.is_empty())
            && let Some(append) = &options.append_entry
        {
            append(
                CODEMODE_STORE_ENTRY_TYPE,
                CodemodeStoreEntryData {
                    set: writes.set.clone(),
                    delete: writes.delete.clone(),
                },
            )?;
        }
        if let Some(value) = result.value() {
            script_output.push(
                match image_block(value).filter(|_| nested_output.auto_output) {
                    Some((data, mime_type)) => CodemodeOutputItem::image(data, mime_type),
                    None => CodemodeOutputItem::text(value_text(value)),
                },
            );
        }
    }
    if nested_output.auto_output
        && script_output.is_empty()
        && matches!(result.calls(), [call] if call.status != CodemodeCallStatus::Cancelled)
        && let Some(text) = nested_output.first_call_text.lock().take()
    {
        script_output.push(CodemodeOutputItem::text(text));
    }
    let mut items = format_output(&script_output);
    if let Some(error) = result.error().filter(|_| !lean_result) {
        items.push(text_block(format!(
            "Script error:\n{}\n\n{}",
            format_error(error),
            format_call_summary(&calls.lock())
        )));
    }
    let generated = generated_images.load(Ordering::SeqCst);
    if generated > 0
        && !items
            .iter()
            .any(|item| matches!(item, InputContent::Image(_)))
    {
        items.push(text_block(format!(
            "Note: models.generateImages() returned {generated} image{} that the script did not show. Show each image block of result.output with image(block).",
            if generated == 1 { "" } else { "s" }
        )));
    }

    let (truncated, full_output_path) = truncate_output(
        join_adjacent_text(items),
        parsed
            .options
            .max_output_tokens
            .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS),
        options
            .experimental_setting_is("/codemode/outputCap", "bash")
            .then_some(DEFAULT_MAX_BYTES),
        &temp_dir,
    )
    .await;
    let mut content = join_adjacent_text(save_images(truncated, &temp_dir).await);
    let failure_lines = nested_output.failure_lines(&result);
    let surfaced_failures = !failure_lines.is_empty();
    let is_error = !result.is_ok() || surfaced_failures;
    if !lean_result {
        let status = if is_error { "failed" } else { "completed" };
        content.insert(
            0,
            text_block(format!(
                "Script {status}\nWall time {} seconds\nOutput:\n",
                wall_time(started_at)
            )),
        );
    } else if let Some(error) = result.error() {
        let error = truncate_text(
            &format_error(error),
            DEFAULT_MAX_OUTPUT_TOKENS as usize * CHARS_PER_TOKEN,
        );
        content.insert(
            0,
            text_block(format!(
                "Script failed: {error}\n\n{}",
                format_call_summary(&calls.lock())
            )),
        );
    }
    if let Some(repl) = &mut repl {
        repl.notice(&mut content);
    }
    if surfaced_failures {
        content.insert(0, text_block(failure_lines.join("\n")));
    }
    Ok(AgentToolResult {
        content: Some(content),
        details: Some(snapshot(
            &calls,
            full_output_path,
            lean_result,
            surfaced_failures,
        )),
        usage: model_usage.lock().take(),
        is_error: is_error.then_some(true),
        ..Default::default()
    })
}
