use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use pixy_agent::types::{AgentToolResult, ToolExecution};
use serde_json::{Map, json};
use tokio_util::sync::CancellationToken;

use super::SystemPromptContribution;
use super::declared_tool;
use super::path_utils::{FileFuture, path_exists, resolve_to_cwd};
use super::scan_issues::ScanIssues;
use super::shared::{
    ABORTED, abortable, floored_limit, js_number, number_arg, optional_string_arg, string_arg,
    text_result, throw_if_aborted, truncation_value, unbounded_lines,
};
use super::truncate::{DEFAULT_MAX_BYTES, format_size, truncate_head};
use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};
use crate::utils::git_excludes::global_git_excludes;
use crate::utils::paths::strip_verbatim_prefix;
use crate::utils::platform::HostPlatform;

pub const FIND_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Find files by glob pattern (respects .gitignore)",
        guidelines: &[],
    };

const DEFAULT_LIMIT: usize = 1000;

#[derive(Clone, Debug)]
pub struct FindGlobOptions {
    pub ignore: Vec<String>,
    pub limit: usize,
}

/// Pluggable operations for the find tool. Override `glob` to delegate file search to remote systems.
pub trait FindOperations: Send + Sync {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, bool>;

    fn glob<'a>(
        &'a self,
        _pattern: &'a str,
        _cwd: &'a Path,
        _options: &'a FindGlobOptions,
    ) -> Option<FileFuture<'a, Vec<String>>> {
        None
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalFindOperations;

impl FindOperations for LocalFindOperations {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, bool> {
        Box::pin(path_exists(path))
    }
}

#[derive(Clone, Default)]
pub struct FindToolOptions {
    pub operations: Option<Arc<dyn FindOperations>>,
}

impl fmt::Debug for FindToolOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FindToolOptions")
            .field("operations", &self.operations.is_some())
            .finish()
    }
}

fn is_absolute(platform: HostPlatform, path: &str) -> bool {
    if path.starts_with('/') {
        return true;
    }
    if !platform.is_windows() {
        return false;
    }
    let bytes = path.as_bytes();
    path.starts_with('\\')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

struct SplitPath {
    drive: String,
    components: Vec<String>,
}

fn split_path(platform: HostPlatform, path: &str) -> SplitPath {
    let normalized = if platform.is_windows() {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let (drive, rest) = match normalized.as_bytes() {
        [b'/', b'/', ..] if platform.is_windows() => {
            let mut parts = normalized[2..].splitn(3, '/');
            let server = parts.next().unwrap_or_default();
            let share = parts.next().unwrap_or_default();
            (
                format!("//{server}/{share}").to_ascii_lowercase(),
                parts.next().unwrap_or_default().to_owned(),
            )
        }
        [letter, b':', ..] if platform.is_windows() && letter.is_ascii_alphabetic() => (
            normalized[..2].to_ascii_lowercase(),
            normalized[2..].to_owned(),
        ),
        _ => (String::new(), normalized),
    };
    let mut components: Vec<String> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            part => components.push(part.to_owned()),
        }
    }
    SplitPath { drive, components }
}

fn same_component(platform: HostPlatform, left: &str, right: &str) -> bool {
    if platform.is_windows() {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

fn node_relative(platform: HostPlatform, from: &str, to: &str) -> String {
    let from = split_path(platform, from);
    let to_split = split_path(platform, to);
    if from.drive != to_split.drive {
        return to.to_owned();
    }
    let common = from
        .components
        .iter()
        .zip(&to_split.components)
        .take_while(|(left, right)| same_component(platform, left, right))
        .count();
    let mut parts: Vec<&str> = vec![".."; from.components.len() - common];
    parts.extend(to_split.components[common..].iter().map(String::as_str));
    parts.join("/")
}

/// Relativize a find result against the search root and normalize it to posix separators.
pub fn relativize_find_result_path(
    result_path: &str,
    search_path: &str,
    platform: HostPlatform,
) -> String {
    let had_trailing_separator =
        result_path.ends_with('/') || (platform.is_windows() && result_path.ends_with('\\'));
    let relative = if is_absolute(platform, result_path) {
        node_relative(platform, search_path, result_path)
    } else {
        result_path.to_owned()
    };
    let mut posix = if platform.is_windows() {
        relative.replace('\\', "/")
    } else {
        relative
    };
    if had_trailing_separator && !posix.ends_with('/') {
        posix.push('/');
    }
    posix
}

#[derive(Default)]
struct FindOutcome {
    stored: Vec<String>,
    count: usize,
    output_bytes: usize,
    result_limit_reached: bool,
    issues: ScanIssues,
}

struct FindRequest {
    search_path: PathBuf,
    matcher: Option<GlobMatcher>,
    mode: MatchMode,
    limit: usize,
    require_git: bool,
    global_ignore: Option<PathBuf>,
    git_global_ignore: Option<PathBuf>,
    cwd: PathBuf,
}

#[derive(Clone, Copy)]
enum MatchMode {
    BaseName,
    RelativePath,
    AbsolutePath,
}

fn strip_leading_dot_slash(pattern: &str) -> &str {
    let mut rest = pattern;
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    rest
}

fn normalize_match_path(platform: HostPlatform, path: &str) -> String {
    if !platform.is_windows() {
        return path.to_owned();
    }
    let normalized = path.replace('\\', "/");
    if !normalized.starts_with("//?/") {
        return normalized;
    }
    let native = normalized.replace('/', "\\");
    strip_verbatim_prefix(Path::new(&native))
        .to_string_lossy()
        .replace('\\', "/")
}

fn run_find(request: &FindRequest, signal: &CancellationToken) -> Result<FindOutcome, String> {
    let platform = HostPlatform::current();
    let mut builder = WalkBuilder::new(&request.search_path);
    builder
        .hidden(false)
        .git_global(false)
        .current_dir(&request.cwd)
        .require_git(request.require_git)
        .add_custom_ignore_filename(".fdignore")
        .sort_by_file_name(|left, right| left.cmp(right));
    if let Some(global_ignore) = &request.global_ignore {
        let _ = builder.add_ignore(global_ignore);
    }
    if let Some(git_ignore) = &request.git_global_ignore {
        let _ = builder.add_ignore(git_ignore);
    }
    let mut outcome = FindOutcome::default();
    for entry in builder.build() {
        if signal.is_cancelled() {
            return Err(ABORTED.to_owned());
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.depth() == Some(0) => return Err(error.to_string()),
            Err(error) => {
                outcome.issues.record_walk(&request.search_path, &error);
                continue;
            }
        };
        if entry.depth() == 0 {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(&request.search_path)
            .unwrap_or(entry.path())
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let matched = match &request.matcher {
            None => true,
            Some(matcher) => match request.mode {
                MatchMode::BaseName => matcher.is_match(entry.file_name()),
                MatchMode::RelativePath => matcher.is_match(&relative),
                MatchMode::AbsolutePath => matcher.is_match(normalize_match_path(
                    platform,
                    &entry.path().to_string_lossy(),
                )),
            },
        };
        if !matched {
            continue;
        }
        let is_directory = entry.file_type().is_some_and(|kind| kind.is_dir());
        let result = if is_directory {
            format!("{relative}/")
        } else {
            relative
        };
        if outcome.count == request.limit {
            outcome.result_limit_reached = true;
            break;
        }
        outcome.count += 1;
        let result_bytes = result.len() + 1;
        if outcome.output_bytes.saturating_sub(1) <= DEFAULT_MAX_BYTES {
            outcome.stored.push(result);
        }
        outcome.output_bytes += result_bytes;
    }
    Ok(outcome)
}

fn no_files() -> AgentToolResult {
    text_result("No files found matching pattern".to_owned(), Map::new())
}

fn format_default_outcome(outcome: FindOutcome, limit: usize) -> Result<AgentToolResult, String> {
    if outcome.count == 0 {
        if outcome.issues.is_empty() {
            return Ok(no_files());
        }
        let notices: Vec<String> = outcome.issues.notices().collect();
        return Ok(text_result(
            format!(
                "No files found matching pattern in readable paths\n\n[{}]",
                notices.join(". ")
            ),
            Map::new(),
        ));
    }
    let mut truncation = truncate_head(&outcome.stored.join("\n"), unbounded_lines());
    truncation.total_lines = outcome.count;
    truncation.total_bytes = outcome.output_bytes.saturating_sub(1);
    let mut output = truncation.content.clone();
    let mut details = Map::new();
    let mut notices: Vec<String> = Vec::new();
    if outcome.result_limit_reached {
        notices.push(format!(
            "{limit} results limit reached. Use limit={} for more, or refine pattern",
            js_number(limit as f64 * 2.0)
        ));
        details.insert("resultLimitReached".to_owned(), json!(limit));
    }
    if truncation.truncated {
        notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
        details.insert("truncation".to_owned(), truncation_value(&truncation)?);
    }
    notices.extend(outcome.issues.notices());
    if !notices.is_empty() {
        output.push_str(&format!("\n\n[{}]", notices.join(". ")));
    }
    Ok(text_result(output, details))
}

fn format_custom_results(
    results: &[String],
    search_path: &Path,
    limit: usize,
) -> Result<AgentToolResult, String> {
    if results.is_empty() {
        return Ok(no_files());
    }
    let result_limit_reached = results.len() > limit;
    let search_text = search_path.to_string_lossy();
    let relativized: Vec<String> = results
        .iter()
        .take(limit)
        .map(|result| relativize_find_result_path(result, &search_text, HostPlatform::current()))
        .collect();
    let truncation = truncate_head(&relativized.join("\n"), unbounded_lines());
    let mut output = truncation.content.clone();
    let mut details = Map::new();
    let mut notices: Vec<String> = Vec::new();
    if result_limit_reached {
        notices.push(format!("{limit} results limit reached"));
        details.insert("resultLimitReached".to_owned(), json!(limit));
    }
    if truncation.truncated {
        notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
        details.insert("truncation".to_owned(), truncation_value(&truncation)?);
    }
    if !notices.is_empty() {
        output.push_str(&format!("\n\n[{}]", notices.join(". ")));
    }
    Ok(text_result(output, details))
}

async fn inside_git_repo(
    operations: &dyn FindOperations,
    search_path: &Path,
    signal: Option<&CancellationToken>,
) -> Result<bool, String> {
    let mut current = search_path.to_path_buf();
    loop {
        throw_if_aborted(signal)?;
        if operations.exists(&current.join(".git")).await {
            return Ok(true);
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => return Ok(false),
        }
    }
}

pub async fn execute_find(
    operations: &dyn FindOperations,
    input: &serde_json::Value,
    cwd: &Path,
    home_dir: &Path,
    global_config_dir: Option<PathBuf>,
    signal: Option<&CancellationToken>,
) -> Result<AgentToolResult, String> {
    let global_config_dir = global_config_dir.map(|dir| cwd.join(dir));
    let pattern = string_arg(input, "Find", "pattern")?;
    let path = optional_string_arg(input, "Find", "path")?;
    let limit = number_arg(input, "Find", "limit")?;
    abortable(signal, async {
        let path = path.filter(|path| !path.is_empty()).unwrap_or(".");
        let search_path = resolve_to_cwd(path, cwd, home_dir).map_err(|error| error.to_string())?;
        let effective_limit = floored_limit(limit, DEFAULT_LIMIT);

        let glob_options = FindGlobOptions {
            ignore: vec!["**/node_modules/**".to_owned(), "**/.git/**".to_owned()],
            limit: effective_limit.saturating_add(1),
        };
        if let Some(glob) = operations.glob(pattern, &search_path, &glob_options) {
            if !operations.exists(&search_path).await {
                return Err(format!("Path not found: {}", search_path.display()));
            }
            throw_if_aborted(signal)?;
            let results = glob.await.map_err(|error| error.message)?;
            throw_if_aborted(signal)?;
            return format_custom_results(&results, &search_path, effective_limit);
        }

        let require_git = inside_git_repo(operations, &search_path, signal).await?;
        throw_if_aborted(signal)?;

        let platform = HostPlatform::current();
        let normalized = normalize_match_path(platform, pattern);
        let effective_pattern = strip_leading_dot_slash(&normalized);
        let is_path_pattern = effective_pattern.contains('/');
        let ignore_case = effective_pattern == effective_pattern.to_lowercase();
        let mode = if !is_path_pattern {
            MatchMode::BaseName
        } else if is_absolute(platform, effective_pattern) {
            MatchMode::AbsolutePath
        } else {
            MatchMode::RelativePath
        };
        let matcher = if effective_pattern.is_empty() {
            None
        } else {
            Some(
                GlobBuilder::new(effective_pattern)
                    .literal_separator(true)
                    .case_insensitive(ignore_case)
                    .build()
                    .map_err(|error| error.to_string())?
                    .compile_matcher(),
            )
        };

        let is_directory = tokio::fs::metadata(&search_path)
            .await
            .is_ok_and(|metadata| metadata.is_dir());
        if !is_directory {
            return Err(format!(
                "[fd error]: Search path '{}' is not a directory.",
                search_path.display()
            ));
        }
        throw_if_aborted(signal)?;

        let git_global_ignore = match &global_config_dir {
            Some(dir) => Some(global_git_excludes(home_dir, dir, cwd).await),
            None => None,
        };
        let request = FindRequest {
            search_path,
            matcher,
            mode,
            limit: effective_limit,
            require_git,
            global_ignore: global_config_dir
                .as_ref()
                .map(|root| root.join("fd").join("ignore")),
            git_global_ignore,
            cwd: cwd.to_path_buf(),
        };
        let token = signal.cloned().unwrap_or_default();
        let outcome = tokio::task::spawn_blocking(move || run_find(&request, &token))
            .await
            .map_err(|error| error.to_string())??;
        format_default_outcome(outcome, effective_limit)
    })
    .await
}

pub fn create_find_tool_definition(options: Option<&FindToolOptions>) -> ToolDefinition {
    let operations: Arc<dyn FindOperations> = options
        .and_then(|options| options.operations.clone())
        .unwrap_or_else(|| Arc::new(LocalFindOperations));
    let mut definition = declared_tool(
        "find",
        format!(
            "Search for files by glob pattern. Returns matching file paths relative to the search directory. Respects .gitignore. Output is truncated to {DEFAULT_LIMIT} results or {}KB (whichever is hit first).",
            DEFAULT_MAX_BYTES / 1024
        ),
        json!({
            "type": "object",
            "required": ["pattern"],
            "properties": {
                "pattern": {"type": "string", "description": "Glob pattern relative to the search directory, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                "path": {"type": "string", "description": "Directory to search in (default: current directory)"},
                "limit": {"type": "number", "description": "Maximum number of results (default: 1000)"}
            }
        }),
    );
    definition.options.prompt_snippet =
        Some(FIND_TOOL_SYSTEM_PROMPT_CONTRIBUTION.snippet.to_owned());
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
                execute_find(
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
    use super::{GlobBuilder, HostPlatform, normalize_match_path};

    #[test]
    fn absolute_globs_match_equivalent_windows_path_forms() {
        for (pattern, candidate) in [
            ("//?/C:/work/app/lib/*.ts", r"C:\work\app\lib\b.ts"),
            ("C:/work/app/lib/*.ts", r"\\?\C:\work\app\lib\b.ts"),
            (
                "//?/UNC/server/share/app/lib/*.ts",
                r"\\server\share\app\lib\b.ts",
            ),
        ] {
            let matcher = GlobBuilder::new(&normalize_match_path(HostPlatform::Win32, pattern))
                .literal_separator(true)
                .build()
                .unwrap()
                .compile_matcher();
            assert!(
                matcher.is_match(normalize_match_path(HostPlatform::Win32, candidate)),
                "{pattern} should match {candidate}"
            );
        }
    }
}
