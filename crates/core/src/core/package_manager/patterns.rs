use std::path::{Path, PathBuf};

use globset::GlobBuilder;
use indexmap::{IndexMap, IndexSet};

use crate::{
    core::resource_support::{relative_path, to_posix},
    utils::paths::normalize_path,
};

pub(super) fn is_pattern(entry: &str) -> bool {
    entry.starts_with(['!', '+', '-']) || entry.contains('*') || entry.contains('?')
}

pub(super) fn is_override_pattern(entry: &str) -> bool {
    entry.starts_with(['!', '+', '-'])
}

pub(super) fn has_glob_pattern(entry: &str) -> bool {
    entry.contains('*') || entry.contains('?')
}

pub(super) fn split_patterns(entries: &[String]) -> (Vec<String>, Vec<String>) {
    let mut plain = Vec::new();
    let mut patterns = Vec::new();
    for entry in entries {
        if is_pattern(entry) {
            patterns.push(entry.clone());
        } else {
            plain.push(entry.clone());
        }
    }
    (plain, patterns)
}

pub(super) fn glob_matches(pattern: &str, text: &str) -> bool {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .is_ok_and(|glob| glob.compile_matcher().is_match(text))
}

struct MatchContext {
    home: PathBuf,
}

impl MatchContext {
    fn normalize(&self, pattern: &str) -> String {
        let normalized = normalize_path(Path::new(pattern), Some(&self.home), None)
            .unwrap_or_else(|_| PathBuf::from(pattern));
        to_posix(&normalized)
    }
}

struct Candidate {
    rel: String,
    name: String,
    full: String,
    skill: Option<(String, String, String)>,
}

fn candidate(file_path: &Path, base_dir: &Path) -> Candidate {
    let name = file_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let skill = (name == "SKILL.md").then(|| {
        let parent = file_path.parent().unwrap_or(file_path);
        (
            to_posix(&relative_path(base_dir, parent)),
            parent
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            to_posix(parent),
        )
    });
    Candidate {
        rel: to_posix(&relative_path(base_dir, file_path)),
        name,
        full: to_posix(file_path),
        skill,
    }
}

fn matches_any_pattern(
    context: &MatchContext,
    file_path: &Path,
    patterns: &[String],
    base_dir: &Path,
) -> bool {
    let candidate = candidate(file_path, base_dir);
    patterns.iter().any(|pattern| {
        let normalized = context.normalize(pattern);
        if glob_matches(&normalized, &candidate.rel)
            || glob_matches(&normalized, &candidate.name)
            || glob_matches(&normalized, &candidate.full)
        {
            return true;
        }
        match &candidate.skill {
            Some((parent_rel, parent_name, parent_full)) => {
                glob_matches(&normalized, parent_rel)
                    || glob_matches(&normalized, parent_name)
                    || glob_matches(&normalized, parent_full)
            }
            None => false,
        }
    })
}

fn normalize_exact_pattern(context: &MatchContext, pattern: &str) -> String {
    let stripped = pattern
        .strip_prefix("./")
        .or_else(|| pattern.strip_prefix(".\\"))
        .unwrap_or(pattern);
    context.normalize(stripped)
}

fn matches_any_exact_pattern(
    context: &MatchContext,
    file_path: &Path,
    patterns: &[String],
    base_dir: &Path,
) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let candidate = candidate(file_path, base_dir);
    patterns.iter().any(|pattern| {
        let normalized = normalize_exact_pattern(context, pattern);
        if normalized == candidate.rel || normalized == candidate.full {
            return true;
        }
        match &candidate.skill {
            Some((parent_rel, _, parent_full)) => {
                normalized == *parent_rel || normalized == *parent_full
            }
            None => false,
        }
    })
}

pub(super) fn get_override_patterns(entries: &[String]) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| is_override_pattern(entry))
        .cloned()
        .collect()
}

pub(super) struct Matcher {
    context: MatchContext,
}

impl Matcher {
    pub(super) fn new(home: &Path) -> Self {
        Self {
            context: MatchContext {
                home: home.to_owned(),
            },
        }
    }

    pub(super) fn is_enabled_by_overrides(
        &self,
        file_path: &Path,
        patterns: &[String],
        base_dir: &Path,
    ) -> bool {
        let overrides = get_override_patterns(patterns);
        let collect = |prefix: char| -> Vec<String> {
            overrides
                .iter()
                .filter_map(|pattern| pattern.strip_prefix(prefix).map(str::to_owned))
                .collect()
        };
        let excludes = collect('!');
        let force_includes = collect('+');
        let force_excludes = collect('-');
        let mut enabled = true;
        if !excludes.is_empty()
            && matches_any_pattern(&self.context, file_path, &excludes, base_dir)
        {
            enabled = false;
        }
        if !force_includes.is_empty()
            && matches_any_exact_pattern(&self.context, file_path, &force_includes, base_dir)
        {
            enabled = true;
        }
        if !force_excludes.is_empty()
            && matches_any_exact_pattern(&self.context, file_path, &force_excludes, base_dir)
        {
            enabled = false;
        }
        enabled
    }

    pub(super) fn apply_patterns(
        &self,
        all_paths: &[PathBuf],
        patterns: &[String],
        base_dir: &Path,
    ) -> IndexSet<PathBuf> {
        let mut includes = Vec::new();
        let mut excludes = Vec::new();
        let mut force_includes = Vec::new();
        let mut force_excludes = Vec::new();
        for pattern in patterns {
            if let Some(rest) = pattern.strip_prefix('+') {
                force_includes.push(rest.to_owned());
            } else if let Some(rest) = pattern.strip_prefix('-') {
                force_excludes.push(rest.to_owned());
            } else if let Some(rest) = pattern.strip_prefix('!') {
                excludes.push(rest.to_owned());
            } else {
                includes.push(pattern.clone());
            }
        }
        let mut result: Vec<PathBuf> = if includes.is_empty() {
            all_paths.to_vec()
        } else {
            all_paths
                .iter()
                .filter(|path| matches_any_pattern(&self.context, path, &includes, base_dir))
                .cloned()
                .collect()
        };
        if !excludes.is_empty() {
            result.retain(|path| !matches_any_pattern(&self.context, path, &excludes, base_dir));
        }
        if !force_includes.is_empty() {
            for path in all_paths {
                if !result.contains(path)
                    && matches_any_exact_pattern(&self.context, path, &force_includes, base_dir)
                {
                    result.push(path.clone());
                }
            }
        }
        if !force_excludes.is_empty() {
            result.retain(|path| {
                !matches_any_exact_pattern(&self.context, path, &force_excludes, base_dir)
            });
        }
        result.into_iter().collect()
    }

    pub(super) fn apply_autoload_disabled_patterns(
        &self,
        all_paths: &[PathBuf],
        patterns: &[String],
        base_dir: &Path,
    ) -> IndexMap<PathBuf, bool> {
        let mut result = IndexMap::new();
        for pattern in patterns {
            let marked = pattern.starts_with(['+', '-', '!']);
            let target = if marked {
                &pattern[1..]
            } else {
                pattern.as_str()
            };
            let enabled = !pattern.starts_with(['-', '!']);
            let exact = pattern.starts_with(['+', '-']);
            let target = vec![target.to_owned()];
            for path in all_paths {
                let matched = if exact {
                    matches_any_exact_pattern(&self.context, path, &target, base_dir)
                } else {
                    matches_any_pattern(&self.context, path, &target, base_dir)
                };
                if matched {
                    result.insert(path.clone(), enabled);
                }
            }
        }
        result
    }
}
