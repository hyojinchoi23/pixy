use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::{WalkBuilder, overrides::OverrideBuilder};
use pixy_agent::types::{AgentToolResult, ToolExecution};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::SystemPromptContribution;
use super::declared_tool;
use super::path_utils::{FileError, FileFuture, resolve_to_cwd};
use super::shared::{
    ABORTED, MAX_SAFE_INTEGER, abortable, bool_arg, floored_limit, js_number, number_arg,
    optional_string_arg, string_arg, text_result, truncation_value, unbounded_lines,
};
use super::truncate::{
    DEFAULT_MAX_BYTES, GREP_MAX_LINE_LENGTH, format_size, truncate_head, truncate_line,
};
use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};
use crate::utils::git_excludes::global_git_excludes;

pub const GREP_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Search file contents for patterns (respects .gitignore)",
        guidelines: &[],
    };

const DEFAULT_LIMIT: usize = 100;

/// Pluggable operations for the grep tool. The search itself always runs in-process.
pub trait GrepOperations: Send + Sync {
    fn is_directory<'a>(&'a self, path: &'a Path) -> FileFuture<'a, bool>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalGrepOperations;

impl GrepOperations for LocalGrepOperations {
    fn is_directory<'a>(&'a self, path: &'a Path) -> FileFuture<'a, bool> {
        Box::pin(async move {
            tokio::fs::metadata(path)
                .await
                .map(|metadata| metadata.is_dir())
                .map_err(|error| FileError::from_io(&error, "stat", path))
        })
    }
}

#[derive(Clone, Default)]
pub struct GrepToolOptions {
    pub operations: Option<Arc<dyn GrepOperations>>,
}

impl fmt::Debug for GrepToolOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GrepToolOptions")
            .field("operations", &self.operations.is_some())
            .finish()
    }
}

struct GrepRequest {
    search_path: PathBuf,
    is_directory: bool,
    pattern: String,
    glob: Option<String>,
    ignore_case: bool,
    literal: bool,
    context: u64,
    limit: usize,
    global_ignore: Option<PathBuf>,
    cwd: PathBuf,
}

#[derive(Default)]
struct GrepOutcome {
    lines: Vec<String>,
    match_count: usize,
    match_limit_reached: bool,
    lines_truncated: bool,
    output_bytes: usize,
    output_line_count: usize,
}

struct Collector<'a> {
    limit: usize,
    context: u64,
    signal: &'a CancellationToken,
    limit_hit: bool,
    trailing_context_end: u64,
    last_file: Option<usize>,
    done: bool,
    aborted: bool,
    outcome: GrepOutcome,
}

impl Collector<'_> {
    fn push_line(
        &mut self,
        file: usize,
        display: &str,
        line_number: u64,
        raw: &[u8],
        is_match: bool,
    ) {
        self.last_file = Some(file);
        let text = String::from_utf8_lossy(raw);
        let without_lf = text.strip_suffix('\n').unwrap_or(&text);
        let sanitized = without_lf.strip_suffix('\r').unwrap_or(without_lf);
        let truncated = truncate_line(sanitized, GREP_MAX_LINE_LENGTH);
        if truncated.was_truncated {
            self.outcome.lines_truncated = true;
        }
        let line = if is_match {
            format!("{display}:{line_number}: {}", truncated.text)
        } else {
            format!("{display}-{line_number}- {}", truncated.text)
        };
        let line_bytes = line.len() + 1;
        if self.outcome.output_bytes.saturating_sub(1) <= DEFAULT_MAX_BYTES {
            self.outcome.lines.push(line);
        }
        self.outcome.output_bytes += line_bytes;
        self.outcome.output_line_count += 1;
    }

    fn on_event(
        &mut self,
        file: usize,
        display: &str,
        line_number: u64,
        raw: &[u8],
        is_match: bool,
    ) -> bool {
        if self.done {
            return false;
        }
        if self.signal.is_cancelled() {
            self.aborted = true;
            self.done = true;
            return false;
        }
        if !self.limit_hit {
            self.push_line(file, display, line_number, raw, is_match);
            if !is_match {
                return true;
            }
            self.outcome.match_count += 1;
            if self.outcome.match_count >= self.limit {
                self.limit_hit = true;
                self.trailing_context_end = line_number.saturating_add(self.context);
            }
            return true;
        }
        let in_window = self.last_file == Some(file) && line_number <= self.trailing_context_end;
        if in_window {
            self.push_line(file, display, line_number, raw, false);
        }
        if is_match {
            self.outcome.match_limit_reached = true;
        }
        if self.outcome.match_limit_reached
            && !(in_window && line_number < self.trailing_context_end)
        {
            self.done = true;
            return false;
        }
        true
    }
}

struct FileSink<'c, 'a> {
    collector: &'c mut Collector<'a>,
    file: usize,
    display: &'c str,
}

impl Sink for FileSink<'_, '_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        Ok(self.collector.on_event(
            self.file,
            self.display,
            mat.line_number().unwrap_or(0),
            mat.bytes(),
            true,
        ))
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, io::Error> {
        Ok(self.collector.on_event(
            self.file,
            self.display,
            context.line_number().unwrap_or(0),
            context.bytes(),
            false,
        ))
    }
}

fn normalize_glob(glob: &str) -> String {
    let (negation, mut rest) = match glob.strip_prefix('!') {
        Some(rest) => ("!", rest),
        None => ("", glob),
    };
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    format!("{negation}{rest}")
}

fn base_name(file: &Path) -> String {
    file.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

fn display_path(search_path: &Path, file: &Path) -> String {
    let relative = file
        .strip_prefix(search_path)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty());
    match relative {
        Some(relative) => relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
            .replace('\\', "/"),
        None => base_name(file),
    }
}

fn build_searcher(context: u64, binary: BinaryDetection) -> Searcher {
    let context = usize::try_from(context).unwrap_or(usize::MAX);
    SearcherBuilder::new()
        .line_number(true)
        .before_context(context)
        .after_context(context)
        .binary_detection(binary)
        .build()
}

struct CancellableReader<'a> {
    file: std::fs::File,
    signal: &'a CancellationToken,
}

impl io::Read for CancellableReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.signal.is_cancelled() {
            return Err(io::Error::other(ABORTED));
        }
        self.file.read(buffer)
    }
}

#[cfg(unix)]
struct PipeReader<'a> {
    chunks: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    pending: std::collections::VecDeque<u8>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    opened: Arc<std::sync::atomic::AtomicBool>,
    path: PathBuf,
    signal: &'a CancellationToken,
}

#[cfg(unix)]
impl Drop for PipeReader<'_> {
    fn drop(&mut self) {
        use std::{os::unix::fs::OpenOptionsExt, sync::atomic::Ordering, time::Duration};

        self.stop.store(true, Ordering::SeqCst);
        for _ in 0..200 {
            if self.opened.load(Ordering::SeqCst) {
                return;
            }
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.path);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(unix)]
impl io::Read for PipeReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        use std::{sync::mpsc::RecvTimeoutError, time::Duration};

        while self.pending.is_empty() {
            if self.signal.is_cancelled() {
                return Err(io::Error::other(ABORTED));
            }
            match self.chunks.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(chunk)) if chunk.is_empty() => return Ok(0),
                Ok(Ok(chunk)) => self.pending.extend(chunk),
                Ok(Err(error)) => return Err(error),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
            }
        }
        let count = buffer.len().min(self.pending.len());
        for slot in &mut buffer[..count] {
            *slot = self.pending.pop_front().unwrap_or_default();
        }
        Ok(count)
    }
}

#[cfg(unix)]
fn search_fifo(
    searcher: &mut Searcher,
    matcher: &grep_regex::RegexMatcher,
    path: &Path,
    signal: &CancellationToken,
    sink: &mut FileSink<'_, '_>,
) -> io::Result<()> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt, sync::atomic::Ordering, time::Duration};

    let (sender, chunks) = std::sync::mpsc::channel();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (reading, settled, source) = (stop.clone(), opened.clone(), path.to_path_buf());
    std::thread::Builder::new()
        .name("pixy-grep-pipe".into())
        .spawn(move || {
            let connected = std::fs::File::open(&source);
            settled.store(true, Ordering::SeqCst);
            let connected = match connected {
                Ok(file) => file,
                Err(error) => {
                    let _ = sender.send(Err(error));
                    return;
                }
            };
            if reading.load(Ordering::SeqCst) {
                return;
            }
            let mut file = match std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&source)
            {
                Ok(file) => file,
                Err(error) => {
                    let _ = sender.send(Err(error));
                    return;
                }
            };
            let mut buffer = vec![0u8; 8192];
            while !reading.load(Ordering::SeqCst) {
                match file.read(&mut buffer) {
                    Ok(0) => {
                        let _ = sender.send(Ok(Vec::new()));
                        break;
                    }
                    Ok(count) => {
                        if reading.load(Ordering::SeqCst)
                            || sender.send(Ok(buffer[..count].to_vec())).is_err()
                        {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
            drop(connected);
        })?;
    searcher.search_reader(
        matcher,
        PipeReader {
            chunks,
            pending: std::collections::VecDeque::new(),
            stop,
            opened,
            path: path.to_path_buf(),
            signal,
        },
        sink,
    )
}

fn search_file(
    searcher: &mut Searcher,
    matcher: &grep_regex::RegexMatcher,
    path: &Path,
    signal: &CancellationToken,
    sink: &mut FileSink<'_, '_>,
) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;

        if std::fs::metadata(path)?.file_type().is_fifo() {
            return search_fifo(searcher, matcher, path, signal, sink);
        }
    }
    let file = std::fs::File::open(path)?;
    searcher.search_reader(matcher, CancellableReader { file, signal }, sink)
}

fn run_grep(request: &GrepRequest, signal: &CancellationToken) -> Result<GrepOutcome, String> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(request.ignore_case)
        .fixed_strings(request.literal)
        .line_terminator(Some(b'\n'))
        .build(&request.pattern)
        .map_err(|error| error.to_string().trim().to_owned())?;
    let mut errors: Vec<String> = Vec::new();
    let mut collector = Collector {
        limit: request.limit,
        context: request.context,
        signal,
        limit_hit: false,
        trailing_context_end: 0,
        last_file: None,
        done: false,
        aborted: false,
        outcome: GrepOutcome::default(),
    };

    let overrides = match &request.glob {
        Some(glob) => {
            let mut overrides = OverrideBuilder::new(&request.search_path);
            overrides
                .add(&normalize_glob(glob))
                .map_err(|error| error.to_string())?;
            Some(overrides.build().map_err(|error| error.to_string())?)
        }
        None => None,
    };

    if !request.is_directory {
        let mut searcher = build_searcher(request.context, BinaryDetection::convert(0));
        let display = base_name(&request.search_path);
        let mut sink = FileSink {
            collector: &mut collector,
            file: 0,
            display: &display,
        };
        if let Err(error) = search_file(
            &mut searcher,
            &matcher,
            &request.search_path,
            signal,
            &mut sink,
        ) {
            if signal.is_cancelled() {
                collector.aborted = true;
            } else {
                errors.push(format!("rg: {}: {error}", request.search_path.display()));
            }
        }
    } else {
        let mut builder = WalkBuilder::new(&request.search_path);
        builder
            .hidden(false)
            .git_global(false)
            .current_dir(&request.cwd)
            .add_custom_ignore_filename(".rgignore")
            .sort_by_file_name(|left, right| left.cmp(right));
        if let Some(global_ignore) = &request.global_ignore {
            let _ = builder.add_ignore(global_ignore);
        }
        if let Some(overrides) = overrides {
            builder.overrides(overrides);
        }
        let mut searcher = build_searcher(request.context, BinaryDetection::quit(0));
        for (index, entry) in builder.build().enumerate() {
            if collector.done {
                break;
            }
            if signal.is_cancelled() {
                collector.aborted = true;
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    errors.push(rg_walk_error(&request.search_path, &error));
                    continue;
                }
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let display = display_path(&request.search_path, entry.path());
            let mut sink = FileSink {
                collector: &mut collector,
                file: index,
                display: &display,
            };
            if let Err(error) =
                search_file(&mut searcher, &matcher, entry.path(), signal, &mut sink)
            {
                if signal.is_cancelled() {
                    collector.aborted = true;
                    break;
                }
                errors.push(format!("rg: ./{display}: {error}"));
            }
        }
    }

    if collector.aborted {
        return Err(ABORTED.to_owned());
    }
    if !errors.is_empty() && !collector.done {
        return Err(errors.join("\n"));
    }
    Ok(collector.outcome)
}

fn rg_walk_error(search_path: &Path, error: &ignore::Error) -> String {
    let text = error.to_string();
    let root = search_path.display().to_string();
    match text.strip_prefix(&root) {
        Some(rest) => format!("rg: .{rest}"),
        None => format!("rg: {text}"),
    }
}

fn format_outcome(outcome: GrepOutcome, limit: usize) -> Result<AgentToolResult, String> {
    if outcome.match_count == 0 {
        return Ok(text_result("No matches found".to_owned(), Map::new()));
    }
    let mut truncation = truncate_head(&outcome.lines.join("\n"), unbounded_lines());
    truncation.total_lines = outcome.output_line_count;
    truncation.total_bytes = outcome.output_bytes.saturating_sub(1);
    let mut output = truncation.content.clone();
    let mut details = Map::new();
    let mut notices: Vec<String> = Vec::new();
    if outcome.match_limit_reached {
        notices.push(format!(
            "{limit} matches limit reached. Use limit={} for more, or refine pattern",
            js_number(limit as f64 * 2.0)
        ));
        details.insert("matchLimitReached".to_owned(), json!(limit));
    }
    if truncation.truncated {
        notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
        details.insert("truncation".to_owned(), truncation_value(&truncation)?);
    }
    if outcome.lines_truncated {
        notices.push(format!(
            "Some lines truncated to {GREP_MAX_LINE_LENGTH} chars. Use read tool to see full lines"
        ));
        details.insert("linesTruncated".to_owned(), Value::Bool(true));
    }
    if !notices.is_empty() {
        output.push_str(&format!("\n\n[{}]", notices.join(". ")));
    }
    Ok(text_result(output, details))
}

pub async fn execute_grep(
    operations: &dyn GrepOperations,
    input: &Value,
    cwd: &Path,
    home_dir: &Path,
    global_config_dir: Option<PathBuf>,
    signal: Option<&CancellationToken>,
) -> Result<AgentToolResult, String> {
    let global_config_dir = global_config_dir.map(|dir| cwd.join(dir));
    let pattern = string_arg(input, "Grep", "pattern")?.to_owned();
    let path = optional_string_arg(input, "Grep", "path")?;
    let glob = optional_string_arg(input, "Grep", "glob")?;
    let ignore_case = bool_arg(input, "Grep", "ignoreCase")?.unwrap_or(false);
    let literal = bool_arg(input, "Grep", "literal")?.unwrap_or(false);
    let context = number_arg(input, "Grep", "context")?;
    let limit = number_arg(input, "Grep", "limit")?;
    abortable(signal, async {
        let path = path.filter(|path| !path.is_empty()).unwrap_or(".");
        let search_path = resolve_to_cwd(path, cwd, home_dir).map_err(|error| error.to_string())?;
        let is_directory = operations
            .is_directory(&search_path)
            .await
            .map_err(|_| format!("Path not found: {}", search_path.display()))?;
        let context = context
            .filter(|context| *context > 0.0)
            .map_or(0, |context| {
                context.floor().min(MAX_SAFE_INTEGER as f64) as u64
            });
        let limit = floored_limit(limit, DEFAULT_LIMIT);
        let global_ignore = match &global_config_dir {
            Some(dir) => Some(global_git_excludes(home_dir, dir, cwd).await),
            None => None,
        };
        let request = GrepRequest {
            search_path,
            is_directory,
            pattern,
            glob: glob.filter(|glob| !glob.is_empty()).map(str::to_owned),
            ignore_case,
            literal,
            context,
            limit,
            global_ignore,
            cwd: cwd.to_path_buf(),
        };
        let token = signal.cloned().unwrap_or_default();
        let outcome = tokio::task::spawn_blocking(move || run_grep(&request, &token))
            .await
            .map_err(|error| error.to_string())??;
        format_outcome(outcome, limit)
    })
    .await
}

pub fn create_grep_tool_definition(options: Option<&GrepToolOptions>) -> ToolDefinition {
    let operations: Arc<dyn GrepOperations> = options
        .and_then(|options| options.operations.clone())
        .unwrap_or_else(|| Arc::new(LocalGrepOperations));
    let mut definition = declared_tool(
        "grep",
        format!(
            "Search file contents for a pattern. Returns matching lines with file paths and line numbers. Respects .gitignore. Output is truncated to {DEFAULT_LIMIT} matches or {}KB (whichever is hit first). Long lines are truncated to {GREP_MAX_LINE_LENGTH} chars.",
            DEFAULT_MAX_BYTES / 1024
        ),
        json!({
            "type": "object",
            "required": ["pattern"],
            "properties": {
                "pattern": {"type": "string", "description": "Search pattern (regex or literal string)"},
                "path": {"type": "string", "description": "Directory or file to search (default: current directory)"},
                "glob": {"type": "string", "description": "Filter files by glob pattern relative to path, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                "ignoreCase": {"type": "boolean", "description": "Case-insensitive search (default: false)"},
                "literal": {"type": "boolean", "description": "Treat pattern as literal string instead of regex (default: false)"},
                "context": {"type": "number", "description": "Number of lines to show before and after each match (default: 0)"},
                "limit": {"type": "number", "description": "Maximum number of matches to return (default: 100)"}
            }
        }),
    );
    definition.options.prompt_snippet =
        Some(GREP_TOOL_SYSTEM_PROMPT_CONTRIBUTION.snippet.to_owned());
    definition.execute = Arc::new(
        move |(execution, context): (ToolExecution, ExtensionToolContext)| {
            let operations = operations.clone();
            Box::pin(async move {
                let cwd = context.session.cwd()?;
                let home_dir = context.session.home_dir()?;
                let global_config_dir = match context.session.env("XDG_CONFIG_HOME")? {
                    Some(dir) if !dir.is_empty() => PathBuf::from(dir),
                    _ => home_dir.join(".config"),
                };
                execute_grep(
                    operations.as_ref(),
                    &execution.args,
                    &cwd,
                    &home_dir,
                    Some(global_config_dir),
                    execution.signal.as_ref(),
                )
                .await
            })
        },
    );
    definition
}
