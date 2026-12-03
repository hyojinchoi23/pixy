use std::{fs, path::Path, sync::LazyLock};

use regress::Regex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangelogEntry {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub content: String,
}

pub enum ChangelogVersion<'a> {
    Text(&'a str),
    Entry(&'a ChangelogEntry),
}

impl<'a> From<&'a str> for ChangelogVersion<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value)
    }
}

impl<'a> From<&'a ChangelogEntry> for ChangelogVersion<'a> {
    fn from(value: &'a ChangelogEntry) -> Self {
        Self::Entry(value)
    }
}

const GITHUB_REPO: &str = "earendil-works/pi";
const CHANGELOG_LINK_BASE_PATH: &str = "packages/coding-agent";

static URL_SCHEME_RE: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::with_flags("^[a-z][a-z0-9+.-]*:", "i").expect("valid scheme regex")
});
static INLINE_MARKDOWN_LINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::with_flags(r"(!?\[[^\]\n]+\]\()([^\s)]+)((?:\s+[^)]*)?\))", "g")
        .expect("valid link regex")
});
static VERSION_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::new(r"##\s+\[?(\d+)\.(\d+)\.(\d+)\]?").expect("valid version regex")
});
static LAST_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)").expect("valid last version regex")
});

fn normalize_tag(version: &ChangelogVersion<'_>) -> String {
    let text = match version {
        ChangelogVersion::Text(text) => (*text).to_owned(),
        ChangelogVersion::Entry(entry) => {
            format!("{}.{}.{}", entry.major, entry.minor, entry.patch)
        }
    };
    if text.starts_with('v') {
        text
    } else {
        format!("v{text}")
    }
}

fn posix_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let mut normalized = parts.join("/");
    if normalized.is_empty() && !absolute {
        normalized = ".".into();
    }
    if trailing && !normalized.is_empty() && normalized != "." {
        normalized.push('/');
    } else if trailing && normalized == "." {
        normalized = "./".into();
    }
    if absolute {
        format!("/{normalized}")
    } else {
        normalized
    }
}

fn posix_basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

fn split_local_target(target: &str) -> (String, String, String) {
    let (before_hash, fragment) = match target.find('#') {
        Some(index) => (&target[..index], &target[index..]),
        None => (target, ""),
    };
    match before_hash.find('?') {
        Some(index) => (
            fragment.to_owned(),
            before_hash[..index].to_owned(),
            before_hash[index..].to_owned(),
        ),
        None => (fragment.to_owned(), before_hash.to_owned(), String::new()),
    }
}

fn resolve_repository_path(target_path: &str) -> Option<String> {
    let normalized = target_path.replace('\\', "/");
    let joined = if normalized.starts_with('/') {
        posix_normalize(normalized.trim_start_matches('/'))
    } else {
        posix_normalize(&format!("{CHANGELOG_LINK_BASE_PATH}/{normalized}"))
    };
    if joined == "." || joined == ".." || joined.starts_with("../") {
        return None;
    }
    Some(joined)
}

fn is_directory_target(original_path: &str, repository_path: &str) -> bool {
    original_path.ends_with('/') || !posix_basename(repository_path).contains('.')
}

fn encode_uri(value: &str) -> String {
    const KEEP: &[u8] = b";,/?:@&=+$-_.!~*'()#";
    let mut output = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || KEEP.contains(&byte) {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn canonicalize_legacy_repo(target: &str) -> String {
    for owner in ["badlogic", "earendil-works"] {
        let prefix = format!("https://github.com/{owner}/pi-mono");
        if let Some(rest) = target.strip_prefix(&prefix)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return format!("https://github.com/{GITHUB_REPO}{rest}");
        }
    }
    target.to_owned()
}

fn normalize_changelog_link_target(target: &str, tag: &str) -> String {
    let mut canonical = canonicalize_legacy_repo(target);
    let repo_url = format!("https://github.com/{GITHUB_REPO}");
    for route in ["blob", "tree"] {
        for branch in ["main", "master"] {
            let floating = format!("{repo_url}/{route}/{branch}/");
            if let Some(rest) = canonical.strip_prefix(&floating) {
                canonical = format!("{repo_url}/{route}/{tag}/{rest}");
            }
        }
    }
    if canonical.starts_with('#')
        || canonical.starts_with("//")
        || URL_SCHEME_RE.find(&canonical).is_some()
    {
        return canonical;
    }
    let (fragment, path_part, query) = split_local_target(&canonical);
    if path_part.is_empty() {
        return canonical;
    }
    let Some(repository_path) = resolve_repository_path(&path_part) else {
        return canonical;
    };
    let route = if is_directory_target(&path_part, &repository_path) {
        "tree"
    } else {
        "blob"
    };
    format!(
        "https://github.com/{GITHUB_REPO}/{route}/{tag}/{}{query}{fragment}",
        encode_uri(&repository_path)
    )
}

pub fn normalize_changelog_links<'a>(
    markdown: &str,
    version: impl Into<ChangelogVersion<'a>>,
) -> String {
    let tag = normalize_tag(&version.into());
    INLINE_MARKDOWN_LINK_RE.replace_all_with(markdown, |found| {
        let group = |index: usize| found.group(index).map_or("", |range| &markdown[range]);
        format!(
            "{}{}{}",
            group(1),
            normalize_changelog_link_target(group(2), &tag),
            group(3)
        )
    })
}

fn push_entry(entries: &mut Vec<ChangelogEntry>, version: Option<(u64, u64, u64)>, lines: &[&str]) {
    if let Some((major, minor, patch)) = version
        && !lines.is_empty()
    {
        entries.push(ChangelogEntry {
            major,
            minor,
            patch,
            content: super::text::trim_js(&lines.join("\n")).to_owned(),
        });
    }
}

fn parse_number(text: &str) -> u64 {
    text.parse().unwrap_or(u64::MAX)
}

/// Parse changelog entries from CHANGELOG.md.
/// Scans for `##` lines and collects content until the next `##` or EOF.
pub fn parse_changelog(changelog_path: &Path) -> Vec<ChangelogEntry> {
    if !changelog_path.exists() {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(changelog_path) else {
        return Vec::new();
    };
    let content = String::from_utf8_lossy(&bytes);
    let mut entries = Vec::new();
    let mut current_lines: Vec<&str> = Vec::new();
    let mut current_version: Option<(u64, u64, u64)> = None;
    for line in content.split('\n') {
        if line.starts_with("## ") {
            push_entry(&mut entries, current_version, &current_lines);
            match VERSION_HEADER_RE.find(line) {
                Some(found) => {
                    let part = |index: usize| {
                        found
                            .group(index)
                            .map_or(0, |range| parse_number(&line[range]))
                    };
                    current_version = Some((part(1), part(2), part(3)));
                    current_lines = vec![line];
                }
                None => {
                    current_version = None;
                    current_lines = Vec::new();
                }
            }
        } else if current_version.is_some() {
            current_lines.push(line);
        }
    }
    push_entry(&mut entries, current_version, &current_lines);
    entries
}

pub fn compare_versions(v1: &ChangelogEntry, v2: &ChangelogEntry) -> std::cmp::Ordering {
    (v1.major, v1.minor, v1.patch).cmp(&(v2.major, v2.minor, v2.patch))
}

/// Entries newer than `last_version`, or `None` when it has no major.minor.patch to compare against.
pub fn get_new_entries(
    entries: &[ChangelogEntry],
    last_version: &str,
) -> Option<Vec<ChangelogEntry>> {
    let trimmed = super::text::trim_js(last_version);
    let found = LAST_VERSION_RE.find(trimmed)?;
    let part = |index: usize| {
        found
            .group(index)
            .map_or(0, |range| parse_number(&trimmed[range]))
    };
    let last = ChangelogEntry {
        major: part(1),
        minor: part(2),
        patch: part(3),
        content: String::new(),
    };
    Some(
        entries
            .iter()
            .filter(|entry| compare_versions(entry, &last).is_gt())
            .cloned()
            .collect(),
    )
}
