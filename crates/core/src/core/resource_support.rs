use std::{
    fs,
    path::{MAIN_SEPARATOR, Path, PathBuf},
};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::utils::{
    paths::{PathInputOptions, normalize_components, resolve_path_with},
    text::{is_js_whitespace, trim_js},
};

use super::session_environment::SessionEnvironment;

pub(crate) fn to_posix(path: &Path) -> String {
    let text = path.to_string_lossy();
    if MAIN_SEPARATOR == '/' {
        text.into_owned()
    } else {
        text.replace(MAIN_SEPARATOR, "/")
    }
}

pub(crate) fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from = normalize_components(from);
    let to = normalize_components(to);
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(left, right)| left == right)
        .count();
    let mut result = PathBuf::new();
    for _ in common..from_parts.len() {
        result.push("..");
    }
    for part in &to_parts[common..] {
        result.push(part.as_os_str());
    }
    result
}

pub(crate) fn resolve_path(
    environment: &SessionEnvironment,
    input: &str,
    base_dir: Option<&Path>,
    options: &PathInputOptions,
) -> PathBuf {
    resolve_path_with(
        input,
        base_dir,
        options,
        environment.home_dir(),
        environment.cwd(),
    )
    .unwrap_or_else(|_| normalize_components(Path::new(input)))
}

pub(crate) fn resolve_in(environment: &SessionEnvironment, input: &Path) -> PathBuf {
    resolve_path(
        environment,
        &input.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    )
}

pub(crate) struct DirEntryInfo {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_file: bool,
}

pub(crate) fn read_dir_entries(dir: &Path) -> Vec<DirEntryInfo> {
    let Ok(reader) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for entry in reader.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let (is_dir, is_file) = if file_type.is_symlink() {
            match fs::metadata(&path) {
                Ok(metadata) => (metadata.is_dir(), metadata.is_file()),
                Err(_) => continue,
            }
        } else {
            (file_type.is_dir(), file_type.is_file())
        };
        entries.push(DirEntryInfo {
            name,
            path,
            is_dir,
            is_file,
        });
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    entries
}

const IGNORE_FILE_NAMES: [&str; 3] = [".gitignore", ".ignore", ".fdignore"];

fn prefix_ignore_pattern(line: &str, prefix: &str) -> Option<String> {
    let trimmed = trim_js(line);
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('#') && !trimmed.starts_with("\\#") {
        return None;
    }
    let mut pattern = line;
    let mut negated = false;
    if let Some(rest) = pattern.strip_prefix('!') {
        negated = true;
        pattern = rest;
    } else if let Some(rest) = pattern.strip_prefix("\\!") {
        pattern = rest;
    }
    if let Some(rest) = pattern.strip_prefix('/') {
        pattern = rest;
    }
    let prefixed = format!("{prefix}{pattern}");
    Some(if negated {
        format!("!{prefixed}")
    } else {
        prefixed
    })
}

pub(crate) struct IgnoreSet {
    root: PathBuf,
    lines: Vec<String>,
    matcher: Gitignore,
}

impl IgnoreSet {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            lines: Vec::new(),
            matcher: Gitignore::empty(),
        }
    }

    pub(crate) fn add_rules(&mut self, dir: &Path) {
        let relative_dir = relative_path(&self.root, dir);
        let prefix = if relative_dir.as_os_str().is_empty() {
            String::new()
        } else {
            format!("{}/", to_posix(&relative_dir))
        };
        let before = self.lines.len();
        for name in IGNORE_FILE_NAMES {
            let ignore_path = dir.join(name);
            let Ok(bytes) = fs::read(&ignore_path) else {
                continue;
            };
            let content = String::from_utf8_lossy(&bytes);
            let patterns: Vec<String> = content
                .split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line))
                .filter_map(|line| prefix_ignore_pattern(line, &prefix))
                .collect();
            self.lines.extend(patterns);
        }
        if self.lines.len() != before {
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        let mut builder = GitignoreBuilder::new(&self.root);
        for line in &self.lines {
            let _ = builder.add_line(None, line);
        }
        self.matcher = builder.build().unwrap_or_else(|_| Gitignore::empty());
    }

    pub(crate) fn ignores(&self, relative_posix: &str) -> bool {
        let is_dir = relative_posix.ends_with('/');
        let path = relative_posix.trim_end_matches('/');
        if path.is_empty() {
            return false;
        }
        self.matcher
            .matched_path_or_any_parents(Path::new(path), is_dir)
            .is_ignore()
    }
}

pub(crate) fn frontmatter_string<'a>(
    frontmatter: &'a serde_json::Value,
    key: &str,
) -> Option<&'a str> {
    frontmatter.get(key)?.as_str()
}

pub(crate) fn is_js_blank(value: &str) -> bool {
    value.chars().all(is_js_whitespace)
}

pub(crate) fn js_length(value: &str) -> usize {
    value.encode_utf16().count()
}
