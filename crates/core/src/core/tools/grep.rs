use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{
    BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkFinish,
    SinkMatch,
};
use ignore::{WalkBuilder, overrides::OverrideBuilder};
use pixy_agent::types::{AgentToolResult, ToolExecution};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::SystemPromptContribution;
use super::declared_tool;
use super::path_utils::{FileError, FileFuture, resolve_to_cwd};
use super::scan_issues::{ScanIssues, quote_scan_path};
use super::shared::{
    ABORTED, MAX_SAFE_INTEGER, abortable, bool_arg, floored_limit, js_number, number_arg,
    optional_string_arg, string_arg, text_result, truncation_value,
};
use super::truncate::{
    DEFAULT_MAX_BYTES, GREP_MAX_LINE_LENGTH, TruncatedBy, TruncationResult, format_size,
};
use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};
use crate::utils::git_excludes::global_git_excludes;

pub const GREP_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Search file contents for patterns (respects .gitignore)",
        guidelines: &[],
    };

const DEFAULT_LIMIT: usize = 100;
const FILE_MATCH_LIMIT: usize = 20;
const RETAINED_BYTES: usize = 64 * 1024;
const OMITTED_COUNT_LIMIT: usize = 1000;
const MATCH_COUNT_CAP: usize = OMITTED_COUNT_LIMIT + FILE_MATCH_LIMIT + 1;
const NATIVE_CONTEXT_LIMIT: u64 = 128;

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

#[derive(Clone, Copy, Default)]
struct Omitted {
    count: usize,
    overall: bool,
    per_file: bool,
    size: bool,
    capped: bool,
}

impl Omitted {
    fn include(&mut self, other: Self) {
        self.count += other.count.min(OMITTED_COUNT_LIMIT);
        self.overall |= other.overall;
        self.per_file |= other.per_file;
        self.size |= other.size;
        self.capped |= other.count > OMITTED_COUNT_LIMIT;
    }

    fn label(self) -> String {
        if self.count > OMITTED_COUNT_LIMIT {
            format!("{OMITTED_COUNT_LIMIT}+")
        } else {
            self.count.to_string()
        }
    }
}

struct Row {
    text: String,
    shortened: bool,
    matched: bool,
}

impl Row {
    fn bytes(&self) -> usize {
        self.text.len() + 1
    }
}

#[derive(Clone, Copy, Default)]
struct ContentCount {
    lines: usize,
    bytes: usize,
    last: u64,
    inexact_bytes: bool,
}

impl ContentCount {
    fn add(&mut self, first: u64, last: u64, bytes: usize) {
        self.lines += usize::try_from(last - first + 1).unwrap_or(usize::MAX);
        self.bytes += bytes + gap(self.last, first);
        self.last = last;
    }
}

fn gap(previous: u64, next: u64) -> usize {
    if previous != 0 && next > previous + 1 {
        3
    } else {
        0
    }
}

#[derive(Default)]
struct FileBlock {
    header: String,
    seen: usize,
    omitted_overall: bool,
    omitted_per_file: bool,
    logical: ContentCount,
    previous: Vec<(u64, ContentCount)>,
    last_match: u64,
    rows: BTreeMap<u64, Row>,
    matches: Vec<u64>,
    rendered_bytes: usize,
    count_only: bool,
}

impl FileBlock {
    fn allocated(&self) -> usize {
        self.previous.len() + usize::from(self.last_match != 0)
    }

    fn omitted(&self, directory: bool) -> Omitted {
        let allocated = if directory {
            self.allocated()
        } else {
            self.seen
        };
        Omitted {
            count: self.seen - self.matches.len(),
            overall: self.omitted_overall,
            per_file: self.omitted_per_file,
            size: self.matches.len() < allocated,
            capped: false,
        }
    }

    fn marker(&self, directory: bool) -> Option<String> {
        if directory {
            omission_marker(self.omitted(true))
        } else {
            None
        }
    }

    fn output_bytes(&self, directory: bool) -> usize {
        self.header.len()
            + self.rendered_bytes
            + self.marker(directory).map_or(0, |marker| marker.len() + 1)
    }

    fn neighbors(&self, number: u64) -> (u64, Option<u64>) {
        use std::ops::Bound::{Excluded, Unbounded};
        let previous = self.rows.range(..number).next_back().map_or(0, |(n, _)| *n);
        let next = self
            .rows
            .range((Excluded(number), Unbounded))
            .next()
            .map(|(n, _)| *n);
        (previous, next)
    }

    fn row_cost(&self, number: u64, row: &Row) -> usize {
        let (previous, next) = self.neighbors(number);
        row.bytes() + gap(previous, number) + next.map_or(0, |next| gap(number, next))
            - next.map_or(0, |next| gap(previous, next))
    }

    fn insert(&mut self, number: u64, row: Row) {
        self.rendered_bytes += self.row_cost(number, &row);
        if row.matched {
            self.matches.push(number);
        }
        self.rows.insert(number, row);
    }

    fn remove(&mut self, number: u64) -> Option<Row> {
        let row = self.rows.remove(&number)?;
        self.rendered_bytes -= self.row_cost(number, &row);
        Some(row)
    }
}

fn omission_marker(omitted: Omitted) -> Option<String> {
    (omitted.count > 0).then(|| format!("[+{} more]", omitted.label()))
}

struct UnshowableFile {
    header_bytes: usize,
    seen: usize,
    logical: ContentCount,
}

#[derive(Default)]
struct UnshowableFiles {
    count: usize,
    lines: usize,
    bytes: usize,
    inexact_bytes: bool,
    omitted: Omitted,
}

impl UnshowableFiles {
    fn include(&mut self, file: UnshowableFile) {
        let omitted = Omitted {
            count: file.seen - 1,
            ..Omitted::default()
        };
        self.count += 1;
        self.lines += file.logical.lines;
        self.bytes += file.header_bytes
            + file.logical.bytes
            + omission_marker(omitted).map_or(0, |marker| marker.len() + 1);
        self.inexact_bytes |= file.logical.inexact_bytes;
        self.omitted.include(Omitted {
            count: file.seen,
            size: true,
            ..Omitted::default()
        });
    }
}

struct ReclaimedAllocation {
    file: usize,
    last_match: u64,
    logical: ContentCount,
    omitted_overall: bool,
}

struct FileTransaction {
    file: usize,
    overall_limit: bool,
    allocation: Option<ReclaimedAllocation>,
    rows: Vec<(usize, u64, Row)>,
}

#[derive(Default)]
struct Collector {
    files: Vec<FileBlock>,
    matching_files: usize,
    first_blocks_bytes: usize,
    unshowable: UnshowableFiles,
    contexts: BTreeSet<(usize, u64)>,
    extra_files: BTreeSet<usize>,
    retained_extras: BTreeSet<usize>,
    used: usize,
    allocated: usize,
    overall_limit: bool,
    stopped: bool,
    binary_skips: usize,
    issues: ScanIssues,
    transaction: Option<FileTransaction>,
}

impl Collector {
    fn remove(&mut self, file: usize, number: u64) {
        if let Some(row) = self.files[file].remove(number) {
            self.used -= row.bytes();
            if !row.matched {
                self.contexts.remove(&(file, number));
            }
            if let Some(transaction) = &mut self.transaction
                && file < transaction.file
            {
                transaction.rows.push((file, number, row));
            }
        }
    }

    fn cut_tail(&mut self, file: usize, last: u64, previous: u64, context: u64) {
        let keep_through = previous.saturating_add(context).min(last - 1);
        while let Some((&number, _)) = self.files[file].rows.last_key_value() {
            if number <= keep_through {
                break;
            }
            self.remove(file, number);
        }
    }

    fn evict_allocation(&mut self, context: u64) {
        if let Some(&file) = self.extra_files.last()
            && let Some((previous, logical)) = self.files[file].previous.pop()
        {
            let block = &mut self.files[file];
            let last = block.last_match;
            if let Some(transaction) = &mut self.transaction {
                transaction.allocation = Some(ReclaimedAllocation {
                    file,
                    last_match: last,
                    logical: block.logical,
                    omitted_overall: block.omitted_overall,
                });
            }
            block.last_match = previous;
            block.logical = logical;
            block.omitted_overall = true;
            self.overall_limit = true;
            self.allocated -= 1;
            if block.previous.is_empty() {
                self.extra_files.remove(&file);
            }
            if block.matches.last() == Some(&last) {
                self.pop_retained_match(file);
                self.cut_tail(file, last, previous, context);
            }
        }
    }

    fn remove_extra_match(&mut self, file: usize, context: u64) {
        if let [.., previous, last] = self.files[file].matches.as_slice() {
            let (previous, last) = (*previous, *last);
            self.pop_retained_match(file);
            self.cut_tail(file, last, previous, context);
        }
    }

    fn pop_retained_match(&mut self, file: usize) {
        let matches = &mut self.files[file].matches;
        matches.pop();
        if matches.len() <= 1 {
            self.retained_extras.remove(&file);
        }
    }

    fn store(&mut self, file: usize, number: u64, row: Row) {
        if !row.matched {
            self.contexts.insert((file, number));
        } else if self.files[file].matches.len() == 1 {
            self.retained_extras.insert(file);
        }
        self.used += row.bytes();
        self.files[file].insert(number, row);
    }

    fn make_match_room(&mut self, bytes: usize, first: bool, context: u64) {
        while self.used + bytes > RETAINED_BYTES {
            if let Some(&(file, number)) = self.contexts.last() {
                self.remove(file, number);
            } else if first && let Some(&file) = self.retained_extras.last() {
                self.remove_extra_match(file, context);
            } else {
                break;
            }
        }
    }

    fn settle_file(&mut self, binary: bool) {
        let transaction = self.transaction.take();
        if !binary {
            return;
        }
        self.binary_skips += 1;
        let Some(transaction) = transaction else {
            return;
        };
        if let Some(block) = self.files.pop() {
            self.allocated -= block.allocated();
            for (number, row) in block.rows {
                self.used -= row.bytes();
                if !row.matched {
                    self.contexts.remove(&(transaction.file, number));
                }
            }
            self.extra_files.remove(&transaction.file);
            self.retained_extras.remove(&transaction.file);
        }
        self.overall_limit = transaction.overall_limit;
        if let Some(reclaimed) = transaction.allocation {
            let block = &mut self.files[reclaimed.file];
            block.previous.push((block.last_match, block.logical));
            block.last_match = reclaimed.last_match;
            block.logical = reclaimed.logical;
            block.omitted_overall = reclaimed.omitted_overall;
            self.allocated += 1;
            self.extra_files.insert(reclaimed.file);
        }
        for (file, number, row) in transaction.rows.into_iter().rev() {
            self.store(file, number, row);
        }
    }
}

struct FileSink<'a> {
    collector: &'a mut Collector,
    request: &'a GrepRequest,
    matcher: &'a RegexMatcher,
    signal: &'a CancellationToken,
    path: &'a Path,
    file: Option<usize>,
    unshowable: Option<UnshowableFile>,
    first_block_bytes: usize,
    probe_matches: usize,
    pending: VecDeque<(u64, Row)>,
    pending_bytes: usize,
    before: ContentCount,
    last_seen_match: u64,
    after_allocated: bool,
    binary: bool,
}

impl<'a> FileSink<'a> {
    fn new(
        collector: &'a mut Collector,
        request: &'a GrepRequest,
        matcher: &'a RegexMatcher,
        signal: &'a CancellationToken,
        path: &'a Path,
    ) -> Self {
        Self {
            collector,
            request,
            matcher,
            signal,
            path,
            file: None,
            unshowable: None,
            first_block_bytes: 0,
            probe_matches: 0,
            pending: VecDeque::new(),
            pending_bytes: 0,
            before: ContentCount::default(),
            last_seen_match: 0,
            after_allocated: false,
            binary: false,
        }
    }

    fn search(&mut self, searcher: &mut Searcher) -> io::Result<()> {
        let result = search_file(searcher, self.matcher, self.path, self.signal, self);
        self.collector.settle_file(self.binary);
        if self.request.is_directory && !self.binary && self.last_seen_match != 0 {
            if self.probe_matches != 0 {
                self.collector.stopped = true;
            } else {
                self.collector.matching_files += 1;
                self.collector.first_blocks_bytes += self.first_block_bytes;
                if let Some(file) = self.unshowable.take() {
                    if self.collector.allocated == self.request.limit {
                        self.collector.evict_allocation(self.request.context);
                    }
                    self.collector.allocated += 1;
                    self.collector.unshowable.include(file);
                }
            }
        }
        result
    }

    fn drop_before(&mut self, available: usize, first_line: u64) {
        while self.pending_bytes > available
            || self.pending.front().is_some_and(|(n, _)| *n < first_line)
        {
            let Some((_, row)) = self.pending.pop_front() else {
                break;
            };
            self.pending_bytes -= row.bytes();
        }
    }

    fn before_row(&mut self, number: u64, raw: &[u8]) -> io::Result<()> {
        if self.unshowable.is_some()
            || self.at_file_limit()
            || self.file.is_some_and(|file| {
                self.collector.allocated == self.request.limit
                    || (self.request.is_directory
                        && self.collector.files[file].allocated() == FILE_MATCH_LIMIT)
            })
        {
            return Ok(());
        }
        let window = RowWindow::new(raw, None)?;
        let bytes = window.bytes(number);
        self.before.add(number, number, bytes);
        if self.collector.unshowable.count == 0
            && self
                .file
                .is_none_or(|file| !self.collector.files[file].count_only)
        {
            let first_line = number.saturating_sub(self.request.context.saturating_sub(1));
            self.drop_before(RETAINED_BYTES - bytes, first_line);
            self.pending_bytes += bytes;
            self.pending.push_back((number, window.render(number)));
        }
        Ok(())
    }

    fn after_row(&mut self, number: u64, raw: &[u8]) -> io::Result<()> {
        if !self.after_allocated {
            return Ok(());
        }
        let window = RowWindow::new(raw, None)?;
        let bytes = window.bytes(number);
        if let Some(hidden) = &mut self.unshowable {
            hidden.logical.add(number, number, bytes);
        } else if let Some(file) = self.file {
            let block = &mut self.collector.files[file];
            block.logical.add(number, number, bytes);
            if !block.count_only && self.collector.used + bytes <= RETAINED_BYTES {
                self.collector.store(file, number, window.render(number));
            }
        }
        Ok(())
    }

    fn at_file_limit(&self) -> bool {
        self.request.is_directory && self.collector.matching_files == self.request.limit
    }

    fn header(&self) -> String {
        let path = if self.request.is_directory {
            self.path
                .strip_prefix(&self.request.search_path)
                .unwrap_or(self.path)
        } else {
            self.path.file_name().map_or(self.path, Path::new)
        };
        quote_scan_path(path)
    }

    fn start_file(&mut self, header: String) -> usize {
        let file = self.collector.files.len();
        if self.request.is_directory {
            self.collector.transaction = Some(FileTransaction {
                file,
                overall_limit: self.collector.overall_limit,
                allocation: None,
                rows: Vec::new(),
            });
        }
        if self.collector.allocated == self.request.limit {
            self.collector.evict_allocation(self.request.context);
        }
        self.collector.files.push(FileBlock {
            header,
            ..FileBlock::default()
        });
        self.file = Some(file);
        file
    }

    fn add_before(&mut self, number: u64, logical: &mut ContentCount) {
        let before = std::mem::take(&mut self.before);
        if before.lines == 0 {
            return;
        }
        let first = number
            .saturating_sub(u64::try_from(before.lines).unwrap_or(u64::MAX))
            .max(number.saturating_sub(self.request.context));
        let lines = usize::try_from(before.last - first + 1).unwrap_or(usize::MAX);
        let bytes = if lines == before.lines {
            before.bytes
        } else if lines == self.pending.len() {
            self.pending_bytes
        } else {
            logical.inexact_bytes = true;
            0
        };
        logical.add(first, before.last, bytes);
    }
}

impl Sink for FileSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> io::Result<bool> {
        if self.signal.is_cancelled() {
            return Ok(false);
        }
        let number = mat.line_number().unwrap_or(0);
        self.last_seen_match = number;
        if self.at_file_limit() {
            self.probe_matches += 1;
            return Ok(self.probe_matches < MATCH_COUNT_CAP);
        }
        if let Some(hidden) = &mut self.unshowable {
            self.after_allocated = false;
            hidden.seen += 1;
            return Ok(hidden.seen < OMITTED_COUNT_LIMIT + 2);
        }
        if let Some(file) = self.file {
            let block = &mut self.collector.files[file];
            let overall = self.collector.allocated == self.request.limit;
            let per_file = self.request.is_directory && block.allocated() == FILE_MATCH_LIMIT;
            if self.request.is_directory {
                block.seen += 1;
            }
            if overall || per_file {
                self.after_allocated = false;
                self.collector.overall_limit |= overall;
                self.before = ContentCount::default();
                self.pending.clear();
                self.pending_bytes = 0;
                if self.request.is_directory {
                    block.omitted_overall |= overall;
                    block.omitted_per_file |= per_file;
                }
                return Ok(self.request.is_directory && block.seen < MATCH_COUNT_CAP);
            }
        }
        self.after_allocated = true;
        let window = RowWindow::new(mat.bytes(), Some(self.matcher))?;
        let bytes = window.bytes(number);
        let first = self.file.is_none();
        let file = if let Some(file) = self.file {
            file
        } else {
            let header = self.header();
            let block_bytes =
                header.len() + bytes + usize::from(self.collector.matching_files > 0) * 2;
            if self.request.is_directory
                && (self.collector.unshowable.count > 0
                    || self.collector.first_blocks_bytes + block_bytes > DEFAULT_MAX_BYTES)
            {
                let mut logical = ContentCount::default();
                self.add_before(number, &mut logical);
                logical.add(number, number, bytes);
                self.unshowable = Some(UnshowableFile {
                    header_bytes: header.len(),
                    seen: 1,
                    logical,
                });
                self.pending.clear();
                self.pending_bytes = 0;
                return Ok(true);
            }
            self.first_block_bytes = block_bytes;
            self.start_file(header)
        };
        let block = &mut self.collector.files[file];
        if first && self.request.is_directory {
            block.seen = 1;
        }
        if !self.request.is_directory {
            block.seen += 1;
        }
        if self.request.is_directory && !first {
            block.previous.push((block.last_match, block.logical));
            self.collector.extra_files.insert(file);
        }
        block.last_match = number;
        self.collector.allocated += 1;
        let mut logical = block.logical;
        self.add_before(number, &mut logical);
        logical.add(number, number, bytes);
        let block = &mut self.collector.files[file];
        block.logical = logical;

        if !block.count_only {
            self.collector
                .make_match_room(bytes, first, self.request.context);
            if self.collector.used + bytes <= RETAINED_BYTES {
                self.drop_before(RETAINED_BYTES - self.collector.used - bytes, 0);
                for (n, context) in self.pending.drain(..) {
                    self.collector.store(file, n, context);
                }
                self.collector.store(file, number, window.render(number));
            } else {
                self.collector.files[file].count_only = true;
            }
        }
        self.pending.clear();
        self.pending_bytes = 0;
        Ok(true)
    }

    fn context(&mut self, _searcher: &Searcher, context: &SinkContext<'_>) -> io::Result<bool> {
        if self.signal.is_cancelled() {
            return Ok(false);
        }
        let number = context.line_number().unwrap_or(0);
        match context.kind() {
            SinkContextKind::After => self.after_row(number, context.bytes())?,
            SinkContextKind::Before => self.before_row(number, context.bytes())?,
            SinkContextKind::Other => {
                if self.last_seen_match > 0 && number - self.last_seen_match <= self.request.context
                {
                    self.after_row(number, context.bytes())?;
                } else {
                    self.before_row(number, context.bytes())?;
                }
            }
        }
        Ok(true)
    }

    fn finish(&mut self, _searcher: &Searcher, finish: &SinkFinish) -> io::Result<()> {
        self.binary = self.request.is_directory && finish.binary_byte_offset().is_some();
        Ok(())
    }
}

fn utf16_offset(raw: &[u8], offset: usize, ceil: bool) -> usize {
    let (mut bytes, mut units) = (0, 0);
    for chunk in raw.utf8_chunks() {
        let valid = chunk.valid();
        if offset <= bytes + valid.len() {
            let mut end = offset - bytes;
            while !valid.is_char_boundary(end) {
                if ceil {
                    end += 1;
                } else {
                    end -= 1;
                }
            }
            return units + valid[..end].encode_utf16().count();
        }
        bytes += valid.len();
        units += valid.encode_utf16().count();
        bytes += chunk.invalid().len();
        if offset < bytes {
            return units + usize::from(ceil);
        }
        units += usize::from(!chunk.invalid().is_empty());
    }
    units
}

fn decoded_chars(raw: &[u8]) -> impl Iterator<Item = char> + '_ {
    raw.utf8_chunks().flat_map(|chunk| {
        chunk
            .valid()
            .chars()
            .chain((!chunk.invalid().is_empty()).then_some('\u{fffd}'))
    })
}

struct RowWindow<'a> {
    content: &'a [u8],
    start: usize,
    end: usize,
    length: usize,
    matched: bool,
}

impl<'a> RowWindow<'a> {
    fn new(raw: &'a [u8], matcher: Option<&RegexMatcher>) -> io::Result<Self> {
        let searchable = raw.strip_suffix(b"\n").unwrap_or(raw);
        let content = searchable.strip_suffix(b"\r").unwrap_or(searchable);
        let mut length = 0;
        for c in decoded_chars(content) {
            length += c.len_utf16();
            if matcher.is_none() && length > GREP_MAX_LINE_LENGTH {
                break;
            }
        }
        let start = match matcher {
            Some(matcher) if length > GREP_MAX_LINE_LENGTH => matcher
                .find(searchable)
                .map_err(io::Error::other)?
                .map_or(0, |range| {
                    let start = utf16_offset(content, range.start().min(content.len()), false);
                    let end = utf16_offset(content, range.end().min(content.len()), true);
                    let span = end.saturating_sub(start);
                    if span >= GREP_MAX_LINE_LENGTH {
                        start
                    } else {
                        start
                            .saturating_sub((GREP_MAX_LINE_LENGTH - span) / 2)
                            .min(length - GREP_MAX_LINE_LENGTH)
                    }
                }),
            _ => 0,
        };
        Ok(Self {
            content,
            start,
            end: (start + GREP_MAX_LINE_LENGTH).min(length),
            length,
            matched: matcher.is_some(),
        })
    }

    fn chars(&self) -> impl Iterator<Item = char> + '_ {
        (self.start > 0)
            .then_some('…')
            .into_iter()
            .chain(
                decoded_chars(self.content)
                    .scan(0, |units, c| {
                        let start = *units;
                        *units += c.len_utf16();
                        Some((start, *units, c))
                    })
                    .take_while(|&(_, end, _)| end <= self.end)
                    .filter_map(|(start, _, c)| (start >= self.start).then_some(c)),
            )
            .chain((self.end < self.length).then_some('…'))
    }

    fn bytes(&self, number: u64) -> usize {
        let overhead = usize::try_from(number.max(1).ilog10() + 4).unwrap_or(23);
        overhead + self.chars().map(char::len_utf8).sum::<usize>()
    }

    fn render(&self, number: u64) -> Row {
        let delimiter = if self.matched { ':' } else { '-' };
        let mut text = format!("{number}{delimiter} ");
        text.extend(self.chars());
        Row {
            text,
            shortened: self.length > GREP_MAX_LINE_LENGTH,
            matched: self.matched,
        }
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

fn build_searcher(context: u64, binary: BinaryDetection) -> Searcher {
    let mut builder = SearcherBuilder::new();
    builder.line_number(true).binary_detection(binary);
    if context <= NATIVE_CONTEXT_LIMIT {
        let context = usize::try_from(context).unwrap_or_default();
        builder.before_context(context).after_context(context);
    } else {
        builder.passthru(true);
    }
    builder.build()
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
    sink: &mut FileSink<'_>,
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
    sink: &mut FileSink<'_>,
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

fn run_grep(request: &GrepRequest, signal: &CancellationToken) -> Result<Collector, String> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(request.ignore_case)
        .fixed_strings(request.literal)
        .line_terminator(Some(b'\n'))
        .build(&request.pattern)
        .map_err(|error| error.to_string().trim().to_owned())?;
    let mut collector = Collector::default();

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
        let mut sink = FileSink::new(
            &mut collector,
            request,
            &matcher,
            signal,
            &request.search_path,
        );
        if let Err(error) = sink.search(&mut searcher)
            && !signal.is_cancelled()
        {
            return Err(format!("rg: {}: {error}", request.search_path.display()));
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
        for entry in builder.build() {
            if signal.is_cancelled() {
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if error.depth() == Some(0) {
                        return Err(format!("rg: {error}"));
                    }
                    collector.issues.record_walk(&request.search_path, &error);
                    continue;
                }
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let mut sink = FileSink::new(&mut collector, request, &matcher, signal, entry.path());
            if let Err(error) = sink.search(&mut searcher) {
                if signal.is_cancelled() {
                    break;
                }
                let path = entry
                    .path()
                    .strip_prefix(&request.search_path)
                    .unwrap_or(entry.path());
                collector.issues.record_io(Some(path), &error);
            }
            if collector.stopped {
                break;
            }
        }
    }

    if signal.is_cancelled() {
        return Err(ABORTED.to_owned());
    }
    Ok(collector)
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn format_outcome(
    mut scan: Collector,
    request: &GrepRequest,
    is_cancelled: impl Fn() -> bool,
) -> Result<AgentToolResult, String> {
    let check_cancelled = || {
        if is_cancelled() {
            Err(ABORTED.to_owned())
        } else {
            Ok(())
        }
    };
    check_cancelled()?;
    let GrepRequest {
        limit,
        context,
        is_directory: directory,
        ..
    } = *request;
    let mut details = Map::new();
    let mut notices = Vec::new();
    let mut output = String::new();
    if scan.files.is_empty() && scan.unshowable.count == 0 {
        if scan.issues.is_empty() && scan.binary_skips == 0 {
            return Ok(text_result("No matches found".to_owned(), details));
        }
        output.push_str("No matches found in readable files");
        if scan.binary_skips > 0 {
            notices.push(format!(
                "Skipped {} binary file{}",
                scan.binary_skips,
                plural(scan.binary_skips)
            ));
        }
    }
    if scan.overall_limit || scan.stopped {
        details.insert("matchLimitReached".to_owned(), json!(limit));
    }
    let mut total_lines = scan.unshowable.lines;
    let mut total_bytes = scan.unshowable.bytes;
    let mut inexact_bytes = scan.unshowable.inexact_bytes;
    let mut rendered_bytes = 0;
    let mut shown = 0usize;
    for block in &scan.files {
        check_cancelled()?;
        total_lines += block.logical.lines;
        total_bytes += block.header.len() + block.logical.bytes;
        inexact_bytes |= block.logical.inexact_bytes;
        if directory {
            let untruncated = Omitted {
                count: block.seen - block.allocated(),
                ..Omitted::default()
            };
            total_bytes += omission_marker(untruncated).map_or(0, |marker| marker.len() + 1);
        }
        if !block.matches.is_empty() {
            shown += 1;
            rendered_bytes += block.output_bytes(directory);
        }
    }
    total_bytes += (scan.files.len() + scan.unshowable.count).saturating_sub(1) * 2;
    rendered_bytes += shown.saturating_sub(1) * 2;
    while rendered_bytes > DEFAULT_MAX_BYTES {
        check_cancelled()?;
        let Some(&index) = scan.retained_extras.last() else {
            break;
        };
        let before = scan.files[index].output_bytes(directory);
        scan.remove_extra_match(index, context);
        rendered_bytes = rendered_bytes - before + scan.files[index].output_bytes(directory);
    }
    while rendered_bytes > DEFAULT_MAX_BYTES {
        check_cancelled()?;
        let Some(&(index, number)) = scan.contexts.last() else {
            break;
        };
        let before = scan.files[index].output_bytes(directory);
        scan.remove(index, number);
        rendered_bytes = rendered_bytes - before + scan.files[index].output_bytes(directory);
    }
    for block in scan.files.iter_mut().rev() {
        check_cancelled()?;
        if rendered_bytes <= DEFAULT_MAX_BYTES {
            break;
        }
        if !block.matches.is_empty() {
            shown -= 1;
            rendered_bytes -= block.output_bytes(directory) + usize::from(shown > 0) * 2;
            block.matches.clear();
            block.rows.clear();
        }
    }
    let (mut output_lines, mut partial, mut dropped) = (0, 0, scan.unshowable.count);
    let mut lines_truncated = false;
    let mut omitted = scan.unshowable.omitted;
    for block in scan.files {
        check_cancelled()?;
        let hidden = block.omitted(directory);
        omitted.include(hidden);
        let marker = block.marker(directory);
        if block.matches.is_empty() {
            dropped += 1;
            continue;
        }
        output_lines += block.rows.len();
        partial += usize::from(block.rows.len() < block.logical.lines);
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(&block.header);
        let mut previous = 0;
        for (&number, row) in &block.rows {
            if gap(previous, number) > 0 {
                output.push_str("\n--");
            }
            previous = number;
            output.push('\n');
            output.push_str(&row.text);
            lines_truncated |= row.shortened;
        }
        if let Some(marker) = marker {
            output.push('\n');
            output.push_str(&marker);
        }
    }
    if scan.overall_limit && !directory {
        notices.push(format!(
            "Match limit reached ({limit}). Use limit={} for more, or refine pattern",
            js_number(limit as f64 * 2.0),
        ));
    }
    if omitted.count > 0 {
        let causes = [
            omitted.overall.then_some("overall limit"),
            omitted.per_file.then_some("per-file cap"),
            omitted.size.then_some("output size"),
        ];
        let cause = causes
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" and ");
        let plus = if omitted.capped { "+" } else { "" };
        let hint = if directory {
            "search one file with path=<file> to see more (limit still applies)"
        } else {
            "narrow the pattern or use read with a line range"
        };
        notices.push(format!(
            "{}{plus} matching line{} omitted ({cause}); {hint}",
            omitted.count,
            plural(omitted.count),
        ));
    }
    if scan.stopped {
        notices.push(format!(
            "Stopped after {limit} matching files; more files may match. Narrow path/glob or use limit={}",
            js_number(limit as f64 * 2.0),
        ));
    }
    if partial > 0 || dropped > 0 {
        notices.push(format!(
            "{} limit reached: {partial} partial file{}, {dropped} dropped file{}",
            format_size(DEFAULT_MAX_BYTES),
            plural(partial),
            plural(dropped),
        ));
        let mut truncation = truncation_value(&TruncationResult {
            content: output.clone(),
            truncated: true,
            truncated_by: Some(TruncatedBy::Bytes),
            total_lines,
            total_bytes,
            output_lines,
            output_bytes: output.len(),
            last_line_partial: false,
            first_line_exceeds_limit: output_lines == 0,
            max_lines: MAX_SAFE_INTEGER,
            max_bytes: DEFAULT_MAX_BYTES,
        })?;
        if inexact_bytes && let Some(fields) = truncation.as_object_mut() {
            fields.remove("totalBytes");
        }
        details.insert("truncation".to_owned(), truncation);
    }
    if lines_truncated {
        notices.push(format!(
            "Some lines truncated to {GREP_MAX_LINE_LENGTH} chars. Use read tool to see full lines"
        ));
        details.insert("linesTruncated".to_owned(), Value::Bool(true));
    }
    notices.extend(scan.issues.notices());
    if !notices.is_empty() {
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(&format!("[{}]", notices.join(". ")));
    }
    check_cancelled()?;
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
        tokio::task::spawn_blocking(move || {
            let outcome = run_grep(&request, &token)?;
            format_outcome(outcome, &request, || token.is_cancelled())
        })
        .await
        .map_err(|error| error.to_string())?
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
            "Search file contents for a pattern. Groups numbered matches and optional context by file, with up to {DEFAULT_LIMIT} matches by default and up to {FILE_MATCH_LIMIT} per file in directory searches. Respects .gitignore. Long matching lines show a {GREP_MAX_LINE_LENGTH}-character window around the first match. The {}KB body prioritizes one match per file; a final notice reports incomplete results, including unreadable paths.",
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

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> GrepRequest {
        GrepRequest {
            search_path: PathBuf::from("input"),
            is_directory: true,
            pattern: "needle".into(),
            glob: None,
            ignore_case: false,
            literal: false,
            context: u64::MAX,
            limit: DEFAULT_LIMIT,
            global_ignore: None,
            cwd: PathBuf::new(),
        }
    }

    #[test]
    fn retained_file_blocks_stop_growing_past_the_output_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let mut request = request();
        request.search_path = dir.path().to_path_buf();
        request.cwd = dir.path().to_path_buf();
        request.limit = 4000;
        request.context = 0;
        let line = format!("needle {}", "x".repeat(400));
        for index in 0..3000 {
            std::fs::write(dir.path().join(format!("a{index:04}")), &line).unwrap();
        }
        let collector = run_grep(&request, &CancellationToken::new()).unwrap();
        assert_eq!(collector.files.len(), 122);
    }

    #[test]
    fn huge_context_does_not_grow_the_searchers_input_buffer_on_short_nonmatches() {
        struct MeasuredReader<'a> {
            input: &'a [u8],
            max_buffer: &'a mut usize,
        }

        impl io::Read for MeasuredReader<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                *self.max_buffer = (*self.max_buffer).max(buffer.len());
                self.input.read(buffer)
            }
        }

        let request = request();
        let matcher = RegexMatcherBuilder::new()
            .line_terminator(Some(b'\n'))
            .build(&request.pattern)
            .unwrap();
        let input = b"x\n".repeat(RETAINED_BYTES * 8);
        let mut max_buffer = 0;
        let mut collector = Collector::default();
        let token = CancellationToken::new();
        let mut sink = FileSink::new(
            &mut collector,
            &request,
            &matcher,
            &token,
            &request.search_path,
        );
        build_searcher(request.context, BinaryDetection::none())
            .search_reader(
                &matcher,
                MeasuredReader {
                    input: &input,
                    max_buffer: &mut max_buffer,
                },
                &mut sink,
            )
            .unwrap();
        assert!(max_buffer <= RETAINED_BYTES, "{max_buffer}");
        assert!(sink.pending_bytes <= RETAINED_BYTES);
        assert!(collector.files.is_empty());
    }

    #[test]
    fn cancellation_during_output_assembly_aborts_instead_of_returning_partial_success() {
        let mut collector = Collector::default();
        let matcher = RegexMatcherBuilder::new().build("needle").unwrap();
        for header in ["a", "b", "c"] {
            let file = collector.files.len();
            let row = RowWindow::new(b"needle", Some(&matcher)).unwrap().render(1);
            let mut logical = ContentCount::default();
            logical.add(1, 1, row.bytes());
            collector.files.push(FileBlock {
                header: header.into(),
                seen: 1,
                logical,
                last_match: 1,
                ..FileBlock::default()
            });
            collector.store(file, 1, row);
        }
        let checks = std::cell::Cell::new(0);
        let signal = CancellationToken::new();
        let result = format_outcome(collector, &request(), || {
            checks.set(checks.get() + 1);
            if checks.get() == 7 {
                signal.cancel();
            }
            signal.is_cancelled()
        });
        assert_eq!(result.unwrap_err(), ABORTED);
    }
}
