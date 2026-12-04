use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use globset::GlobBuilder;

use crate::{
    core::{
        pixy_manifest::{PixyManifest, read_pixy_manifest},
        resource_support::{IgnoreSet, read_dir_entries, relative_path, to_posix},
    },
    utils::paths::{canonicalize_path, normalize_components},
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ResourceType {
    Extensions,
    Skills,
    Prompts,
    Themes,
}

pub(super) const RESOURCE_TYPES: [ResourceType; 4] = [
    ResourceType::Extensions,
    ResourceType::Skills,
    ResourceType::Prompts,
    ResourceType::Themes,
];

impl ResourceType {
    pub(super) fn dir_name(self) -> &'static str {
        match self {
            Self::Extensions => "extensions",
            Self::Skills => "skills",
            Self::Prompts => "prompts",
            Self::Themes => "themes",
        }
    }

    fn matches_file(self, name: &str) -> bool {
        match self {
            Self::Extensions => name.ends_with(".ts") || name.ends_with(".js"),
            Self::Skills | Self::Prompts => name.ends_with(".md"),
            Self::Themes => name.ends_with(".json"),
        }
    }
}

pub(super) fn manifest_entries(
    manifest: &PixyManifest,
    kind: ResourceType,
) -> Option<&Vec<String>> {
    match kind {
        ResourceType::Extensions => manifest.extensions.as_ref(),
        ResourceType::Skills => manifest.skills.as_ref(),
        ResourceType::Prompts => manifest.prompts.as_ref(),
        ResourceType::Themes => manifest.themes.as_ref(),
    }
}

pub(super) fn join_resolved(base: &Path, part: &str) -> PathBuf {
    normalize_components(&base.join(part))
}

fn collect_files(
    dir: &Path,
    kind: ResourceType,
    skip_node_modules: bool,
    ignore: Option<&mut IgnoreSet>,
    root: &Path,
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !dir.exists() {
        return files;
    }
    let mut owned;
    let ignore = match ignore {
        Some(ignore) => ignore,
        None => {
            owned = IgnoreSet::new(root);
            &mut owned
        }
    };
    ignore.add_rules(dir);
    for entry in read_dir_entries(dir) {
        if entry.name.starts_with('.') {
            continue;
        }
        if skip_node_modules && entry.name == "node_modules" {
            continue;
        }
        let relative = to_posix(&relative_path(root, &entry.path));
        let ignore_path = if entry.is_dir {
            format!("{relative}/")
        } else {
            relative
        };
        if ignore.ignores(&ignore_path) {
            continue;
        }
        if entry.is_dir {
            files.extend(collect_files(
                &entry.path,
                kind,
                skip_node_modules,
                Some(ignore),
                root,
            ));
        } else if entry.is_file && kind.matches_file(&entry.name) {
            files.push(entry.path);
        }
    }
    files
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SkillDiscoveryMode {
    Pixy,
    Agents,
}

fn collect_skill_entries(
    dir: &Path,
    mode: SkillDiscoveryMode,
    ignore: Option<&mut IgnoreSet>,
    root: &Path,
) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    if !dir.exists() {
        return entries;
    }
    let mut owned;
    let ignore = match ignore {
        Some(ignore) => ignore,
        None => {
            owned = IgnoreSet::new(root);
            &mut owned
        }
    };
    ignore.add_rules(dir);
    let dir_entries = read_dir_entries(dir);
    for entry in &dir_entries {
        if entry.name != "SKILL.md" {
            continue;
        }
        let relative = to_posix(&relative_path(root, &entry.path));
        if entry.is_file && !ignore.ignores(&relative) {
            entries.push(entry.path.clone());
            return entries;
        }
    }
    for entry in &dir_entries {
        if entry.name.starts_with('.') || entry.name == "node_modules" {
            continue;
        }
        let relative = to_posix(&relative_path(root, &entry.path));
        let at_root = dir == root;
        let include_markdown = entry.is_file
            && entry.name.ends_with(".md")
            && !ignore.ignores(&relative)
            && ((mode == SkillDiscoveryMode::Pixy && at_root)
                || (mode == SkillDiscoveryMode::Agents && !at_root));
        if include_markdown {
            entries.push(entry.path.clone());
            continue;
        }
        if !entry.is_dir {
            continue;
        }
        if ignore.ignores(&format!("{relative}/")) {
            continue;
        }
        entries.extend(collect_skill_entries(&entry.path, mode, Some(ignore), root));
    }
    entries
}

pub(super) fn collect_auto_skill_entries(dir: &Path, mode: SkillDiscoveryMode) -> Vec<PathBuf> {
    collect_skill_entries(dir, mode, None, dir)
}

fn find_git_repo_root(start: &Path) -> Option<PathBuf> {
    let mut dir = normalize_components(start);
    loop {
        if dir.join(".git").exists() {
            return Some(dir);
        }
        dir = dir.parent()?.to_owned();
    }
}

pub(super) fn collect_ancestor_agents_skill_dirs(start: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let start = normalize_components(start);
    let git_root = find_git_repo_root(&start);
    let mut dir = start;
    loop {
        dirs.push(dir.join(".agents").join("skills"));
        if git_root.as_ref() == Some(&dir) {
            break;
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_owned(),
            None => break,
        }
    }
    dirs
}

fn collect_flat_entries(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    if !dir.exists() {
        return entries;
    }
    let mut ignore = IgnoreSet::new(dir);
    ignore.add_rules(dir);
    for entry in read_dir_entries(dir) {
        if entry.name.starts_with('.') || entry.name == "node_modules" {
            continue;
        }
        let relative = to_posix(&relative_path(dir, &entry.path));
        if ignore.ignores(&relative) {
            continue;
        }
        if entry.is_file && entry.name.ends_with(extension) {
            entries.push(entry.path);
        }
    }
    entries
}

pub(super) fn collect_auto_prompt_entries(dir: &Path) -> Vec<PathBuf> {
    collect_flat_entries(dir, ".md")
}

pub(super) fn collect_auto_theme_entries(dir: &Path) -> Vec<PathBuf> {
    collect_flat_entries(dir, ".json")
}

fn resolve_extension_entries(dir: &Path) -> Option<Vec<PathBuf>> {
    let package_json = dir.join("package.json");
    if package_json.exists()
        && let Some(manifest) = read_pixy_manifest(&package_json)
        && let Some(extensions) = manifest.extensions.as_ref().filter(|list| !list.is_empty())
    {
        let entries: Vec<_> = extensions
            .iter()
            .map(|entry| join_resolved(dir, entry))
            .filter(|path| path.exists())
            .collect();
        if !entries.is_empty() {
            return Some(entries);
        }
    }
    let index_ts = dir.join("index.ts");
    let index_js = dir.join("index.js");
    if index_ts.exists() {
        return Some(vec![index_ts]);
    }
    if index_js.exists() {
        return Some(vec![index_js]);
    }
    None
}

pub(super) fn collect_auto_extension_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    if !dir.exists() {
        return entries;
    }
    if let Some(root_entries) = resolve_extension_entries(dir) {
        return root_entries;
    }
    let mut ignore = IgnoreSet::new(dir);
    ignore.add_rules(dir);
    for entry in read_dir_entries(dir) {
        if entry.name.starts_with('.') || entry.name == "node_modules" {
            continue;
        }
        let relative = to_posix(&relative_path(dir, &entry.path));
        let ignore_path = if entry.is_dir {
            format!("{relative}/")
        } else {
            relative
        };
        if ignore.ignores(&ignore_path) {
            continue;
        }
        if entry.is_file && (entry.name.ends_with(".ts") || entry.name.ends_with(".js")) {
            entries.push(entry.path);
        } else if entry.is_dir
            && let Some(resolved) = resolve_extension_entries(&entry.path)
        {
            entries.extend(resolved);
        }
    }
    entries
}

pub(super) fn collect_resource_files(dir: &Path, kind: ResourceType) -> Vec<PathBuf> {
    match kind {
        ResourceType::Skills => collect_skill_entries(dir, SkillDiscoveryMode::Pixy, None, dir),
        ResourceType::Extensions => collect_auto_extension_entries(dir),
        _ => collect_files(dir, kind, true, None, dir),
    }
}

pub(super) fn has_manifest_resource_fields(manifest: &PixyManifest) -> bool {
    RESOURCE_TYPES
        .iter()
        .any(|kind| manifest_entries(manifest, *kind).is_some())
}

fn is_path_inside(parent: &Path, child: &Path) -> bool {
    let relative = relative_path(parent, child);
    !relative.as_os_str().is_empty()
        && relative != Path::new("..")
        && !relative.starts_with("..")
        && !relative.is_absolute()
}

pub(super) fn resolve_package_changelog_path(
    package_root: &Path,
    manifest: Option<&PixyManifest>,
) -> Option<PathBuf> {
    let changelog = manifest
        .and_then(|manifest| manifest.changelog_path.as_deref())
        .unwrap_or("CHANGELOG.md");
    if changelog.is_empty() {
        return None;
    }
    let resolved = join_resolved(package_root, changelog);
    if !resolved.exists() {
        return None;
    }
    let canonical_root = canonicalize_path(package_root);
    let canonical_changelog = canonicalize_path(&resolved);
    if !is_path_inside(&canonical_root, &canonical_changelog) {
        return None;
    }
    fs::metadata(&resolved)
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|_| resolved)
}

fn walk_for_glob(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    if depth >= max_depth || !visited.insert(canonicalize_path(dir)) {
        return;
    }
    for entry in read_dir_entries(dir) {
        if entry.name.starts_with('.') {
            continue;
        }
        out.push(entry.path.clone());
        if entry.is_dir {
            walk_for_glob(&entry.path, depth + 1, max_depth, visited, out);
        }
    }
    visited.remove(&canonicalize_path(dir));
}

pub(super) fn expand_package_glob(pattern: &str, root: &Path) -> Vec<PathBuf> {
    let mut pattern = pattern;
    while let Some(rest) = pattern.strip_prefix("./") {
        pattern = rest;
    }
    let pattern = pattern.trim_end_matches('/');
    let Ok(glob) = GlobBuilder::new(pattern).literal_separator(true).build() else {
        return Vec::new();
    };
    let matcher = glob.compile_matcher();
    let mut candidates = Vec::new();
    let max_depth = if pattern.contains("**") {
        usize::MAX
    } else {
        pattern.split('/').count()
    };
    walk_for_glob(root, 0, max_depth, &mut HashSet::new(), &mut candidates);
    let mut matches: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|path| matcher.is_match(to_posix(&relative_path(root, path))))
        .filter(|path| {
            relative_path(root, path).components().all(|part| {
                let text = part.as_os_str().to_string_lossy();
                text == ".." || !text.starts_with('.')
            })
        })
        .collect();
    matches.sort();
    matches
}
