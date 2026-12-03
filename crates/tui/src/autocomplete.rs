use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ignore::WalkBuilder;

use crate::fuzzy::fuzzy_filter;
use crate::js::{self, utf16_len, utf16_slice};
use crate::node_path::{basename, dirname, join};
use crate::terminal_host::TerminalHost;
use crate::utils::is_autocomplete_separator;

const WRAPPERS: [(char, char); 5] = [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>'), ('`', '`')];

fn is_path_delimiter(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '"' | '\'' | '=')
}

fn closer_of(ch: char) -> Option<char> {
    WRAPPERS
        .iter()
        .find(|(opener, _)| *opener == ch)
        .map(|(_, closer)| *closer)
}

fn to_display_path(value: &str) -> String {
    value.replace('\\', "/")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PatternToken {
    Literal(String),
    Separator,
}

struct FdPattern {
    tokens: Vec<PatternToken>,
    full_path: bool,
    ignore_case: bool,
}

impl FdPattern {
    fn new(query: &str) -> Self {
        let normalized = to_display_path(query);
        let full_path = normalized.contains('/');
        let trimmed = normalized.trim_matches('/');
        let tokens = if !full_path || trimmed.is_empty() {
            vec![PatternToken::Literal(normalized.clone())]
        } else {
            let mut tokens = Vec::new();
            for (index, segment) in trimmed
                .split('/')
                .filter(|segment| !segment.is_empty())
                .enumerate()
            {
                if index > 0 {
                    tokens.push(PatternToken::Separator);
                }
                tokens.push(PatternToken::Literal(segment.to_string()));
            }
            if normalized.ends_with('/') {
                tokens.push(PatternToken::Separator);
            }
            tokens
        };
        let ignore_case = !normalized.chars().any(char::is_uppercase);
        let tokens = if ignore_case {
            tokens
                .into_iter()
                .map(|token| match token {
                    PatternToken::Literal(text) => PatternToken::Literal(text.to_lowercase()),
                    PatternToken::Separator => PatternToken::Separator,
                })
                .collect()
        } else {
            tokens
        };
        Self {
            tokens,
            full_path,
            ignore_case,
        }
    }

    fn is_match(&self, haystack: &str) -> bool {
        let chars: Vec<char> = if self.ignore_case {
            haystack.to_lowercase().chars().collect()
        } else {
            haystack.chars().collect()
        };
        (0..=chars.len()).any(|start| Self::match_at(&self.tokens, &chars[start..]))
    }

    fn match_at(tokens: &[PatternToken], chars: &[char]) -> bool {
        let Some((token, rest)) = tokens.split_first() else {
            return true;
        };
        match token {
            PatternToken::Separator => match chars.split_first() {
                Some((&('/' | '\\'), tail)) => Self::match_at(rest, tail),
                _ => false,
            },
            PatternToken::Literal(text) => {
                let literal: Vec<char> = text.chars().collect();
                chars.starts_with(&literal) && Self::match_at(rest, &chars[literal.len()..])
            }
        }
    }
}

pub fn fd_global_ignore_path(host: &dyn TerminalHost) -> Option<String> {
    let config_dir = match host.env("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(host.home_dir()?).join(".config"),
    };
    Some(
        config_dir
            .join("fd")
            .join("ignore")
            .to_string_lossy()
            .into_owned(),
    )
}

fn find_last_delimiter(text: &str) -> Option<usize> {
    let mut last_delimiter = None;
    for (index, character) in text.char_indices() {
        let mut buffer = [0; 4];
        if is_path_delimiter(character)
            || is_autocomplete_separator(character.encode_utf8(&mut buffer))
        {
            last_delimiter = Some(index + character.len_utf8());
        }
    }
    last_delimiter
}

fn strip_leading_wrappers(token: &str) -> &str {
    let mut result = token;
    while let Some(first) = result.chars().next() {
        let Some(closer) = closer_of(first) else {
            break;
        };
        if result[first.len_utf8()..].contains(closer) {
            break;
        }
        result = &result[first.len_utf8()..];
    }
    result
}

fn find_unclosed_quote_start(text: &str) -> Option<usize> {
    let mut in_quotes = false;
    let mut quote_start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'"' {
            in_quotes = !in_quotes;
            if in_quotes {
                quote_start = index;
            }
        }
    }
    in_quotes.then_some(quote_start)
}

fn is_token_start_text(text: &str) -> bool {
    match text.chars().next_back() {
        None => true,
        Some(last) => {
            let mut buffer = [0; 4];
            is_autocomplete_separator(last.encode_utf8(&mut buffer))
        }
    }
}

fn is_token_start(text: &str, index: usize) -> bool {
    let mut start = index;
    while start > 0 && closer_of(char::from(text.as_bytes()[start - 1])).is_some() {
        start -= 1;
    }
    let previous_is_delimiter = start > 0
        && text.as_bytes()[start - 1].is_ascii()
        && is_path_delimiter(char::from(text.as_bytes()[start - 1]));
    previous_is_delimiter || is_token_start_text(&text[..start])
}

fn extract_quoted_prefix(text: &str) -> Option<&str> {
    let quote_start = find_unclosed_quote_start(text)?;

    if quote_start > 0 && text.as_bytes()[quote_start - 1] == b'@' {
        if !is_token_start(text, quote_start - 1) {
            return None;
        }
        return Some(&text[quote_start - 1..]);
    }

    if !is_token_start(text, quote_start) {
        return None;
    }

    Some(&text[quote_start..])
}

struct PathPrefix<'a> {
    raw_prefix: &'a str,
    is_at_prefix: bool,
    is_quoted_prefix: bool,
}

fn parse_path_prefix(prefix: &str) -> PathPrefix<'_> {
    if let Some(raw) = prefix.strip_prefix("@\"") {
        return PathPrefix {
            raw_prefix: raw,
            is_at_prefix: true,
            is_quoted_prefix: true,
        };
    }
    if let Some(raw) = prefix.strip_prefix('"') {
        return PathPrefix {
            raw_prefix: raw,
            is_at_prefix: false,
            is_quoted_prefix: true,
        };
    }
    if let Some(raw) = prefix.strip_prefix('@') {
        return PathPrefix {
            raw_prefix: raw,
            is_at_prefix: true,
            is_quoted_prefix: false,
        };
    }
    PathPrefix {
        raw_prefix: prefix,
        is_at_prefix: false,
        is_quoted_prefix: false,
    }
}

fn build_completion_value(path: &str, is_at_prefix: bool, is_quoted_prefix: bool) -> String {
    let needs_quotes = is_quoted_prefix || is_autocomplete_separator(path);
    let prefix = if is_at_prefix { "@" } else { "" };

    if !needs_quotes {
        return format!("{prefix}{path}");
    }

    format!("{prefix}\"{path}\"")
}

type AbortListener = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct AbortState {
    aborted: AtomicBool,
    listeners: Mutex<Vec<AbortListener>>,
}

impl AbortState {
    fn lock_listeners(&self) -> std::sync::MutexGuard<'_, Vec<AbortListener>> {
        self.listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Clone, Default)]
pub struct AbortSignal(Arc<AbortState>);

impl std::fmt::Debug for AbortSignal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AbortSignal")
            .field("aborted", &self.aborted())
            .finish()
    }
}

impl AbortSignal {
    pub fn aborted(&self) -> bool {
        self.0.aborted.load(Ordering::SeqCst)
    }

    pub fn on_abort(&self, listener: impl FnOnce() + Send + 'static) {
        {
            let mut listeners = self.0.lock_listeners();
            if !self.aborted() {
                listeners.push(Box::new(listener));
                return;
            }
        }
        listener();
    }
}

#[derive(Clone, Debug, Default)]
pub struct AbortController {
    signal: AbortSignal,
}

impl AbortController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn signal(&self) -> AbortSignal {
        self.signal.clone()
    }

    pub fn abort(&self) {
        let listeners = {
            let mut listeners = self.signal.0.lock_listeners();
            if self.signal.0.aborted.swap(true, Ordering::SeqCst) {
                return;
            }
            std::mem::take(&mut *listeners)
        };
        for listener in listeners {
            listener();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FdEntry {
    path: String,
    is_directory: bool,
}

fn walk_directory_with_fd(
    base_dir: &str,
    global_ignore: Option<&str>,
    query: &str,
    max_results: usize,
    signal: &AbortSignal,
    max_depth: Option<usize>,
) -> Vec<FdEntry> {
    if signal.aborted() || max_results == 0 {
        return Vec::new();
    }
    let Ok(root) = std::fs::canonicalize(base_dir) else {
        return Vec::new();
    };
    if !root.is_dir() {
        return Vec::new();
    }
    let pattern = (!query.is_empty()).then(|| FdPattern::new(query));

    let mut builder = WalkBuilder::new(&root);
    builder
        .hidden(false)
        .follow_links(true)
        .require_git(true)
        .max_depth(max_depth)
        .add_custom_ignore_filename(".fdignore")
        .sort_by_file_name(|left, right| left.cmp(right))
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git");
    if let Some(global_ignore) = global_ignore {
        let _ = builder.add_ignore(global_ignore);
    }

    let mut results = Vec::new();
    for entry in builder.build() {
        if signal.aborted() {
            return Vec::new();
        }
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        let is_directory = file_type.is_dir();
        if !is_directory && !file_type.is_file() {
            continue;
        }
        if let Some(pattern) = &pattern {
            let haystack = if pattern.full_path {
                to_display_path(&entry.path().to_string_lossy())
            } else {
                entry.file_name().to_string_lossy().into_owned()
            };
            if !pattern.is_match(&haystack) {
                continue;
            }
        }
        let relative = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        results.push(FdEntry {
            path: if is_directory {
                format!("{relative}/")
            } else {
                relative
            },
            is_directory,
        });
        if results.len() >= max_results {
            break;
        }
    }
    results
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutocompleteItem {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

pub type ArgumentCompletions = Arc<dyn Fn(&str) -> Option<Vec<AutocompleteItem>> + Send + Sync>;

#[derive(Clone, Default)]
pub struct SlashCommand {
    pub name: String,
    pub description: Option<String>,
    pub argument_hint: Option<String>,
    pub get_argument_completions: Option<ArgumentCompletions>,
}

#[derive(Clone)]
pub enum CommandEntry {
    Command(SlashCommand),
    Item(AutocompleteItem),
}

impl CommandEntry {
    fn name(&self) -> &str {
        match self {
            Self::Command(command) => &command.name,
            Self::Item(item) => &item.value,
        }
    }

    fn description(&self) -> Option<&str> {
        match self {
            Self::Command(command) => command.description.as_deref(),
            Self::Item(item) => item.description.as_deref(),
        }
    }

    fn argument_hint(&self) -> Option<&str> {
        match self {
            Self::Command(command) => command.argument_hint.as_deref(),
            Self::Item(_) => None,
        }
    }
}

impl From<SlashCommand> for CommandEntry {
    fn from(command: SlashCommand) -> Self {
        Self::Command(command)
    }
}

impl From<AutocompleteItem> for CommandEntry {
    fn from(item: AutocompleteItem) -> Self {
        Self::Item(item)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutocompleteSuggestions {
    pub items: Vec<AutocompleteItem>,
    pub prefix: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedCompletion {
    pub lines: Vec<String>,
    pub cursor_line: usize,
    pub cursor_col: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SuggestionOptions {
    pub signal: AbortSignal,
    pub force: bool,
}

pub trait PendingSuggestions {
    fn poll(&mut self) -> Option<Option<AutocompleteSuggestions>>;
}

pub enum SuggestionRequest {
    Ready(Option<AutocompleteSuggestions>),
    Pending(Box<dyn PendingSuggestions>),
}

pub trait AutocompleteProvider {
    fn trigger_characters(&self) -> &[String] {
        &[]
    }

    fn get_suggestions(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        options: &SuggestionOptions,
    ) -> Option<AutocompleteSuggestions>;

    fn request_suggestions(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        options: &SuggestionOptions,
    ) -> SuggestionRequest {
        SuggestionRequest::Ready(self.get_suggestions(lines, cursor_line, cursor_col, options))
    }

    fn apply_completion(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> AppliedCompletion;

    fn should_trigger_file_completion(
        &self,
        _lines: &[String],
        _cursor_line: usize,
        _cursor_col: usize,
    ) -> Option<bool> {
        None
    }
}

struct ScopedFuzzyQuery {
    base_dir: String,
    query: String,
    display_base: String,
}

struct CommandItem {
    name: String,
    label: String,
    description: Option<String>,
}

fn bare_command_name(entry: &(usize, CommandItem)) -> &str {
    entry.1.name.strip_prefix("skill:").unwrap_or(&entry.1.name)
}

fn full_command_name(entry: &(usize, CommandItem)) -> &str {
    &entry.1.name
}

fn line_at(lines: &[String], index: usize) -> &str {
    lines.get(index).map_or("", String::as_str)
}

pub struct CombinedAutocompleteProvider {
    commands: Vec<CommandEntry>,
    base_path: String,
    fd_path: Option<String>,
    fd_global_ignore: Option<String>,
    home_dir: String,
}

impl CombinedAutocompleteProvider {
    pub fn new(
        commands: Vec<CommandEntry>,
        base_path: &str,
        fd_path: Option<&str>,
        home_dir: &str,
    ) -> Self {
        Self {
            commands,
            base_path: base_path.to_string(),
            fd_path: fd_path.map(str::to_string),
            fd_global_ignore: None,
            home_dir: home_dir.to_string(),
        }
    }

    #[must_use]
    pub fn with_fd_global_ignore(mut self, path: Option<&str>) -> Self {
        self.fd_global_ignore = path.map(str::to_string);
        self
    }

    fn extract_at_prefix<'a>(&self, text: &'a str) -> Option<&'a str> {
        if let Some(quoted_prefix) = extract_quoted_prefix(text)
            && quoted_prefix.starts_with("@\"")
        {
            return Some(quoted_prefix);
        }

        let token = strip_leading_wrappers(match find_last_delimiter(text) {
            None => text,
            Some(index) => &text[index..],
        });

        token.starts_with('@').then_some(token)
    }

    fn extract_path_prefix<'a>(&self, text: &'a str, force_extract: bool) -> Option<&'a str> {
        if let Some(quoted_prefix) = extract_quoted_prefix(text) {
            return Some(quoted_prefix);
        }

        let path_prefix = strip_leading_wrappers(match find_last_delimiter(text) {
            None => text,
            Some(index) => &text[index..],
        });

        if force_extract {
            return Some(path_prefix);
        }

        if path_prefix.contains('/')
            || path_prefix.starts_with('.')
            || path_prefix.starts_with("~/")
        {
            return Some(path_prefix);
        }

        if path_prefix.is_empty() && !text.is_empty() && is_token_start_text(text) {
            return Some(path_prefix);
        }

        None
    }

    fn expand_home_path(&self, path: &str) -> String {
        if let Some(rest) = path.strip_prefix("~/") {
            let mut expanded = join(&[&self.home_dir, rest]);
            if path.ends_with('/') && !expanded.ends_with('/') {
                expanded.push('/');
            }
            expanded
        } else if path == "~" {
            self.home_dir.clone()
        } else {
            path.to_string()
        }
    }

    fn resolve_scoped_fuzzy_query(&self, raw_query: &str) -> Option<ScopedFuzzyQuery> {
        let normalized_query = to_display_path(raw_query);
        let slash_index = normalized_query.rfind('/')?;

        let display_base = normalized_query[..=slash_index].to_string();
        let query = normalized_query[slash_index + 1..].to_string();

        let base_dir = if display_base.starts_with("~/") {
            self.expand_home_path(&display_base)
        } else if display_base.starts_with('/') {
            display_base.clone()
        } else {
            join(&[&self.base_path, &display_base])
        };

        match std::fs::metadata(&base_dir) {
            Ok(metadata) if metadata.is_dir() => {}
            _ => return None,
        }

        Some(ScopedFuzzyQuery {
            base_dir,
            query,
            display_base,
        })
    }

    fn scoped_path_for_display(display_base: &str, relative_path: &str) -> String {
        let normalized_relative_path = to_display_path(relative_path);
        if display_base == "/" {
            return format!("/{normalized_relative_path}");
        }
        format!(
            "{}{normalized_relative_path}",
            to_display_path(display_base)
        )
    }

    fn get_file_suggestions(&self, prefix: &str) -> Vec<AutocompleteItem> {
        let PathPrefix {
            raw_prefix,
            is_at_prefix,
            is_quoted_prefix,
        } = parse_path_prefix(prefix);
        let mut expanded_prefix = raw_prefix.to_string();

        if expanded_prefix.starts_with('~') {
            expanded_prefix = self.expand_home_path(&expanded_prefix);
        }

        let is_root_prefix = matches!(raw_prefix, "" | "./" | "../" | "~" | "~/" | "/");

        let search_dir: String;
        let search_prefix: String;
        let absolute = raw_prefix.starts_with('~') || expanded_prefix.starts_with('/');
        if is_root_prefix || raw_prefix.ends_with('/') {
            search_dir = if absolute {
                expanded_prefix.clone()
            } else {
                join(&[&self.base_path, &expanded_prefix])
            };
            search_prefix = String::new();
        } else {
            let dir = dirname(&expanded_prefix);
            let file = basename(&expanded_prefix);
            search_dir = if absolute {
                dir
            } else {
                join(&[&self.base_path, &dir])
            };
            search_prefix = file;
        }

        let Ok(entries) = std::fs::read_dir(&search_dir) else {
            return Vec::new();
        };
        let mut suggestions: Vec<AutocompleteItem> = Vec::new();
        let lowered_search_prefix = search_prefix.to_lowercase();

        for entry in entries {
            let Ok(entry) = entry else {
                return Vec::new();
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_lowercase().starts_with(&lowered_search_prefix) {
                continue;
            }

            let file_type = entry.file_type().ok();
            let mut is_directory = file_type.is_some_and(|file_type| file_type.is_dir());
            if !is_directory && file_type.is_some_and(|file_type| file_type.is_symlink()) {
                let full_path = join(&[&search_dir, &name]);
                is_directory = std::fs::metadata(full_path).is_ok_and(|metadata| metadata.is_dir());
            }

            let display_prefix = raw_prefix;
            let mut relative_path = if display_prefix.ends_with('/') {
                format!("{display_prefix}{name}")
            } else if display_prefix.contains('/') || display_prefix.contains('\\') {
                if let Some(home_relative_dir) = display_prefix.strip_prefix("~/") {
                    let dir = dirname(home_relative_dir);
                    if dir == "." {
                        format!("~/{name}")
                    } else {
                        format!("~/{}", join(&[&dir, &name]))
                    }
                } else if display_prefix.starts_with('/') {
                    let dir = dirname(display_prefix);
                    if dir == "/" {
                        format!("/{name}")
                    } else {
                        format!("{dir}/{name}")
                    }
                } else {
                    let mut joined = join(&[&dirname(display_prefix), &name]);
                    if display_prefix.starts_with("./") && !joined.starts_with("./") {
                        joined = format!("./{joined}");
                    }
                    joined
                }
            } else if display_prefix.starts_with('~') {
                format!("~/{name}")
            } else {
                name.clone()
            };

            relative_path = to_display_path(&relative_path);
            let path_value = if is_directory {
                format!("{relative_path}/")
            } else {
                relative_path
            };
            let value = build_completion_value(&path_value, is_at_prefix, is_quoted_prefix);

            suggestions.push(AutocompleteItem {
                value,
                label: format!("{name}{}", if is_directory { "/" } else { "" }),
                description: None,
            });
        }

        suggestions.sort_by(|a, b| {
            let a_is_dir = a.label.ends_with('/');
            let b_is_dir = b.label.ends_with('/');
            b_is_dir
                .cmp(&a_is_dir)
                .then_with(|| js::locale_compare(&a.label, &b.label))
        });

        suggestions
    }

    fn score_entry(file_path: &str, query: &str, is_directory: bool) -> u32 {
        let file_name = basename(file_path);
        let lower_file_name = file_name.to_lowercase();
        let lower_query = query.to_lowercase();

        let mut score = if lower_file_name == lower_query {
            100
        } else if lower_file_name.starts_with(&lower_query) {
            80
        } else if lower_file_name.contains(&lower_query) {
            50
        } else if file_path.to_lowercase().contains(&lower_query) {
            30
        } else {
            0
        };

        if is_directory && score > 0 {
            score += 10;
        }

        score
    }

    fn get_base_dir_suggestions(
        &self,
        base_dir: &str,
        query: &str,
        signal: &AbortSignal,
    ) -> Vec<FdEntry> {
        match &self.fd_path {
            Some(_) if !signal.aborted() => walk_directory_with_fd(
                base_dir,
                self.fd_global_ignore.as_deref(),
                query,
                100,
                signal,
                Some(1),
            ),
            _ => Vec::new(),
        }
    }

    fn get_fuzzy_file_suggestions(
        &self,
        query: &str,
        is_quoted_prefix: bool,
        signal: &AbortSignal,
    ) -> Vec<AutocompleteItem> {
        if self.fd_path.is_none() {
            return Vec::new();
        }
        if signal.aborted() {
            return Vec::new();
        }

        let scoped_query = self.resolve_scoped_fuzzy_query(query);
        let fd_base_dir = scoped_query
            .as_ref()
            .map_or(self.base_path.as_str(), |scoped| scoped.base_dir.as_str());
        let fd_query = scoped_query
            .as_ref()
            .map_or(query, |scoped| scoped.query.as_str());
        let base_dir_entries = self.get_base_dir_suggestions(fd_base_dir, fd_query, signal);
        let recursive_entries = walk_directory_with_fd(
            fd_base_dir,
            self.fd_global_ignore.as_deref(),
            fd_query,
            100,
            signal,
            None,
        );
        let mut seen_paths: HashSet<String> = base_dir_entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        let mut entries = base_dir_entries;
        for entry in recursive_entries {
            if seen_paths.insert(entry.path.clone()) {
                entries.push(entry);
            }
        }
        if signal.aborted() {
            return Vec::new();
        }

        let mut scored_entries: Vec<(FdEntry, u32)> = entries
            .into_iter()
            .map(|entry| {
                let score = if fd_query.is_empty() {
                    1
                } else {
                    Self::score_entry(&entry.path, fd_query, entry.is_directory)
                };
                (entry, score)
            })
            .filter(|(_, score)| *score > 0)
            .collect();

        let depth = |path: &str| {
            to_display_path(path)
                .split('/')
                .filter(|part| !part.is_empty())
                .count()
        };
        scored_entries.sort_by(|(a, a_score), (b, b_score)| {
            b_score
                .cmp(a_score)
                .then_with(|| depth(&a.path).cmp(&depth(&b.path)))
                .then_with(|| utf16_len(&a.path).cmp(&utf16_len(&b.path)))
                .then_with(|| js::locale_compare(&a.path, &b.path))
        });

        let mut suggestions = Vec::new();
        for (entry, _) in scored_entries.into_iter().take(20) {
            let path_without_slash = if entry.is_directory {
                &entry.path[..entry.path.len() - 1]
            } else {
                entry.path.as_str()
            };
            let display_path = match &scoped_query {
                Some(scoped) => {
                    Self::scoped_path_for_display(&scoped.display_base, path_without_slash)
                }
                None => path_without_slash.to_string(),
            };
            let entry_name = basename(path_without_slash);
            let completion_path = if entry.is_directory {
                format!("{display_path}/")
            } else {
                display_path.clone()
            };
            let value = build_completion_value(&completion_path, true, is_quoted_prefix);

            suggestions.push(AutocompleteItem {
                value,
                label: format!("{entry_name}{}", if entry.is_directory { "/" } else { "" }),
                description: Some(display_path),
            });
        }

        suggestions
    }

    fn command_items(&self) -> Vec<(usize, CommandItem)> {
        self.commands
            .iter()
            .enumerate()
            .map(|(index, command)| {
                let name = command.name().to_string();
                let hint = command.argument_hint().filter(|hint| !hint.is_empty());
                let description = command.description().unwrap_or("");
                let full_description = match hint {
                    Some(hint) if !description.is_empty() => format!("{hint} — {description}"),
                    Some(hint) => hint.to_string(),
                    None => description.to_string(),
                };
                (
                    index,
                    CommandItem {
                        label: name.clone(),
                        name,
                        description: (!full_description.is_empty()).then_some(full_description),
                    },
                )
            })
            .collect()
    }

    fn command_suggestions(&self, command_text: &str) -> Option<AutocompleteSuggestions> {
        let Some(space_index) = command_text.find(' ') else {
            let prefix = &command_text[1..];
            let bare_name_matches = fuzzy_filter(self.command_items(), prefix, bare_command_name);
            let bare_name_match_set: HashSet<usize> =
                bare_name_matches.iter().map(|(index, _)| *index).collect();
            let full_name_candidates: Vec<(usize, CommandItem)> = self
                .command_items()
                .into_iter()
                .filter(|(index, item)| {
                    item.name.starts_with("skill:") && !bare_name_match_set.contains(index)
                })
                .collect();
            let full_name_only_matches =
                fuzzy_filter(full_name_candidates, prefix, full_command_name);

            let filtered: Vec<AutocompleteItem> = bare_name_matches
                .into_iter()
                .chain(full_name_only_matches)
                .map(|(_, item)| AutocompleteItem {
                    value: item.name,
                    label: item.label,
                    description: item.description,
                })
                .collect();

            if filtered.is_empty() {
                return None;
            }

            return Some(AutocompleteSuggestions {
                items: filtered,
                prefix: command_text.to_string(),
            });
        };

        let command_name = &command_text[1..space_index];
        let argument_text = &command_text[space_index + 1..];

        let command = self
            .commands
            .iter()
            .find(|command| command.name() == command_name)?;
        let CommandEntry::Command(SlashCommand {
            get_argument_completions: Some(get_argument_completions),
            ..
        }) = command
        else {
            return None;
        };

        let argument_suggestions = get_argument_completions(argument_text)?;
        if argument_suggestions.is_empty() {
            return None;
        }

        Some(AutocompleteSuggestions {
            items: argument_suggestions,
            prefix: argument_text.to_string(),
        })
    }
}

impl AutocompleteProvider for CombinedAutocompleteProvider {
    fn get_suggestions(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        options: &SuggestionOptions,
    ) -> Option<AutocompleteSuggestions> {
        let current_line = line_at(lines, cursor_line);
        let text_before_cursor = utf16_slice(current_line, 0, cursor_col);

        if let Some(at_prefix) = self.extract_at_prefix(text_before_cursor) {
            let PathPrefix {
                raw_prefix,
                is_quoted_prefix,
                ..
            } = parse_path_prefix(at_prefix);
            let suggestions =
                self.get_fuzzy_file_suggestions(raw_prefix, is_quoted_prefix, &options.signal);
            if suggestions.is_empty() {
                return None;
            }

            return Some(AutocompleteSuggestions {
                items: suggestions,
                prefix: at_prefix.to_string(),
            });
        }

        let command_text = text_before_cursor.trim_start_matches(js::whitespace);
        if !options.force && command_text.starts_with('/') {
            return self.command_suggestions(command_text);
        }

        let path_match = self.extract_path_prefix(text_before_cursor, options.force)?;

        let suggestions = self.get_file_suggestions(path_match);
        if suggestions.is_empty() {
            return None;
        }

        Some(AutocompleteSuggestions {
            items: suggestions,
            prefix: path_match.to_string(),
        })
    }

    fn apply_completion(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> AppliedCompletion {
        let current_line = line_at(lines, cursor_line);
        let before_prefix = utf16_slice(
            current_line,
            0,
            cursor_col.saturating_sub(utf16_len(prefix)),
        );
        let after_cursor = utf16_slice(current_line, cursor_col, utf16_len(current_line));
        let is_quoted_prefix = prefix.starts_with('"') || prefix.starts_with("@\"");
        let has_leading_quote_after_cursor = after_cursor.starts_with('"');
        let has_trailing_quote_in_item = item.value.ends_with('"');
        let adjusted_after_cursor =
            if is_quoted_prefix && has_trailing_quote_in_item && has_leading_quote_after_cursor {
                &after_cursor[1..]
            } else {
                after_cursor
            };

        let with_line = |new_line: String| {
            let mut new_lines = lines.to_vec();
            if new_lines.len() <= cursor_line {
                new_lines.resize(cursor_line + 1, String::new());
            }
            new_lines[cursor_line] = new_line;
            new_lines
        };
        let before_length = utf16_len(before_prefix);
        let value_length = utf16_len(&item.value);
        let is_directory = item.label.ends_with('/');
        let has_trailing_quote = item.value.ends_with('"');
        let cursor_offset = if is_directory && has_trailing_quote {
            value_length - 1
        } else {
            value_length
        };

        let is_slash_command = prefix.starts_with('/')
            && before_prefix.trim_matches(js::whitespace).is_empty()
            && !prefix[1..].contains('/');
        if is_slash_command {
            return AppliedCompletion {
                lines: with_line(format!(
                    "{before_prefix}/{} {adjusted_after_cursor}",
                    item.value
                )),
                cursor_line,
                cursor_col: before_length + value_length + 2,
            };
        }

        if prefix.starts_with('@') {
            let suffix = if is_directory { "" } else { " " };
            return AppliedCompletion {
                lines: with_line(format!(
                    "{before_prefix}{}{suffix}{adjusted_after_cursor}",
                    item.value
                )),
                cursor_line,
                cursor_col: before_length + cursor_offset + suffix.len(),
            };
        }

        AppliedCompletion {
            lines: with_line(format!(
                "{before_prefix}{}{adjusted_after_cursor}",
                item.value
            )),
            cursor_line,
            cursor_col: before_length + cursor_offset,
        }
    }

    fn should_trigger_file_completion(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
    ) -> Option<bool> {
        let current_line = line_at(lines, cursor_line);
        let text_before_cursor = utf16_slice(current_line, 0, cursor_col);
        let trimmed = text_before_cursor.trim_matches(js::whitespace);

        Some(!(trimmed.starts_with('/') && !trimmed.contains(' ')))
    }
}
