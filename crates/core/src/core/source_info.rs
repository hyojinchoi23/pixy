use std::path::{Path, PathBuf};

use crate::utils::{
    paths::{canonicalize_path, get_path_comparison_key},
    platform::HostPlatform,
};

use super::package_manager::PathMetadata;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SourceScope {
    User,
    Project,
    Temporary,
}

impl SourceScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Temporary => "temporary",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceOrigin {
    Package,
    TopLevel,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceInfo {
    pub path: PathBuf,
    pub source: String,
    pub scope: SourceScope,
    pub origin: SourceOrigin,
    pub base_dir: Option<PathBuf>,
    pub changelog_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourcePackageIdentity {
    pub source: String,
    pub scope: SourceScope,
}

pub fn get_source_package_key(identity: &SourcePackageIdentity) -> String {
    serde_json::json!({
        "source": identity.source,
        "scope": identity.scope.as_str(),
    })
    .to_string()
}

pub const BUILTIN_PATH_PREFIX: &str = "builtin:";

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn get_synthetic_path_source(path: &Path) -> Option<String> {
    let text = path_text(path);
    if text.starts_with(BUILTIN_PATH_PREFIX) {
        return Some("builtin".to_owned());
    }
    if text.starts_with('<') && text.ends_with('>') {
        let inner = &text[1..text.len() - 1];
        let source = inner.split(':').next().unwrap_or_default();
        return Some(if source.is_empty() {
            "temporary".to_owned()
        } else {
            source.to_owned()
        });
    }
    None
}

pub fn is_synthetic_path(path: &Path) -> bool {
    let text = path_text(path);
    text.starts_with(BUILTIN_PATH_PREFIX) || text.starts_with('<')
}

pub fn get_resource_path_key(path: &Path) -> String {
    if is_synthetic_path(path) {
        path_text(path)
    } else {
        get_path_comparison_key(
            HostPlatform::current(),
            &canonicalize_path(path).to_string_lossy(),
            "",
        )
    }
}

pub fn create_source_info(path: &Path, metadata: &PathMetadata) -> SourceInfo {
    SourceInfo {
        path: path.to_owned(),
        source: metadata.source.clone(),
        scope: metadata.scope,
        origin: metadata.origin,
        base_dir: metadata.base_dir.clone(),
        changelog_path: metadata.changelog_path.clone(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct SyntheticSourceOptions {
    pub source: String,
    pub scope: Option<SourceScope>,
    pub origin: Option<SourceOrigin>,
    pub base_dir: Option<PathBuf>,
    pub changelog_path: Option<PathBuf>,
}

pub fn create_synthetic_source_info(path: &Path, options: SyntheticSourceOptions) -> SourceInfo {
    SourceInfo {
        path: path.to_owned(),
        source: options.source,
        scope: options.scope.unwrap_or(SourceScope::Temporary),
        origin: options.origin.unwrap_or(SourceOrigin::TopLevel),
        base_dir: options.base_dir,
        changelog_path: options.changelog_path,
    }
}
