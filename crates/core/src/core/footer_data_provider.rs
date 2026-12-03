use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::utils::paths::normalize_components;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitPaths {
    pub repo_dir: PathBuf,
    pub common_git_dir: PathBuf,
    pub head_path: PathBuf,
}

pub fn find_git_paths(cwd: &Path) -> Option<GitPaths> {
    let mut dir = cwd.to_owned();
    loop {
        let git_path = dir.join(".git");
        if git_path.exists() {
            let metadata = fs::metadata(&git_path).ok()?;
            if metadata.is_file() {
                let content = fs::read_to_string(&git_path).ok()?;
                if let Some(target) = content.trim().strip_prefix("gitdir: ") {
                    let git_dir = normalize_components(&dir.join(target.trim()));
                    let head_path = git_dir.join("HEAD");
                    if !head_path.exists() {
                        return None;
                    }
                    let common_file = git_dir.join("commondir");
                    let common_git_dir = if common_file.exists() {
                        normalize_components(
                            &git_dir.join(fs::read_to_string(&common_file).ok()?.trim()),
                        )
                    } else {
                        git_dir
                    };
                    return Some(GitPaths {
                        repo_dir: dir,
                        common_git_dir,
                        head_path,
                    });
                }
            } else if metadata.is_dir() {
                let head_path = git_path.join("HEAD");
                if !head_path.exists() {
                    return None;
                }
                return Some(GitPaths {
                    repo_dir: dir,
                    common_git_dir: git_path,
                    head_path,
                });
            }
        }
        dir = dir.parent()?.to_owned();
    }
}
