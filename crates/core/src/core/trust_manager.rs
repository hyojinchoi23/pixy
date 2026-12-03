use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value};
use thiserror::Error;

use crate::utils::{
    paths::{PathInputOptions, canonicalize_path, paths_equal_for_platform, strip_verbatim_prefix},
    text::strip_bom,
};

use super::{
    auth_storage::file_lock::acquire_settings_sync,
    resource_support::{resolve_in, resolve_path},
    session_environment::SessionEnvironment,
};

pub type ProjectTrustDecision = Option<bool>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectTrustStoreEntry {
    pub path: String,
    pub decision: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectTrustUpdate {
    pub path: PathBuf,
    pub decision: ProjectTrustDecision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectTrustOption {
    pub label: String,
    pub trusted: bool,
    pub updates: Vec<ProjectTrustUpdate>,
    pub saved_path: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum TrustStoreError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

type TrustFile = Map<String, Value>;

const TRUST_REQUIRING_PROJECT_CONFIG_RESOURCES: [&str; 8] = [
    "settings.json",
    "mcp.json",
    "extensions",
    "skills",
    "prompts",
    "themes",
    "SYSTEM.md",
    "APPEND_SYSTEM.md",
];

fn normalize_cwd(environment: &SessionEnvironment, cwd: &Path) -> PathBuf {
    canonicalize_path(&resolve_in(environment, cwd))
}

fn trust_key(path: &Path, windows: bool) -> PathBuf {
    if windows {
        strip_verbatim_prefix(path)
    } else {
        path.to_owned()
    }
}

fn normalize_trust_cwd(environment: &SessionEnvironment, cwd: &Path, windows: bool) -> PathBuf {
    trust_key(
        &normalize_cwd(environment, &trust_key(cwd, windows)),
        windows,
    )
}

fn find_trust_file_keys(
    environment: &SessionEnvironment,
    data: &TrustFile,
    path: &Path,
    windows: bool,
) -> Vec<String> {
    let path = trust_key(path, windows);
    data.keys()
        .filter(|key| {
            paths_equal_for_platform(
                &trust_key(Path::new(key), windows),
                &path,
                environment,
                windows,
            )
        })
        .cloned()
        .collect()
}

fn find_nearest_trust_entry(
    environment: &SessionEnvironment,
    data: &TrustFile,
    mut current: PathBuf,
    windows: bool,
) -> Option<ProjectTrustStoreEntry> {
    loop {
        let nearest = find_trust_file_keys(environment, data, &current, windows)
            .into_iter()
            .filter_map(|key| {
                let decision = data.get(&key)?.as_bool()?;
                Some(ProjectTrustStoreEntry {
                    path: key,
                    decision,
                })
            })
            .min_by_key(|entry| entry.decision);
        if nearest.is_some() {
            return nearest;
        }
        let parent = current.parent()?.to_owned();
        current = parent;
    }
}

fn update_trust_entry(
    environment: &SessionEnvironment,
    data: &mut TrustFile,
    path: &Path,
    decision: ProjectTrustDecision,
    windows: bool,
) {
    let key = trust_key(path, windows);
    for existing in find_trust_file_keys(environment, data, &key, windows) {
        data.remove(&existing);
    }
    if let Some(decision) = decision {
        data.insert(key.to_string_lossy().into_owned(), Value::Bool(decision));
    }
}

pub fn get_project_trust_parent_path(
    environment: &SessionEnvironment,
    cwd: &Path,
) -> Option<PathBuf> {
    normalize_cwd(environment, cwd).parent().map(Path::to_owned)
}

pub fn get_project_trust_options(
    environment: &SessionEnvironment,
    cwd: &Path,
    include_session_only: bool,
) -> Vec<ProjectTrustOption> {
    let trust_path = normalize_cwd(environment, cwd);
    let mut options = vec![ProjectTrustOption {
        label: "Trust".to_owned(),
        trusted: true,
        updates: vec![ProjectTrustUpdate {
            path: trust_path.clone(),
            decision: Some(true),
        }],
        saved_path: Some(trust_path.clone()),
    }];
    if let Some(parent) = get_project_trust_parent_path(environment, cwd) {
        options.push(ProjectTrustOption {
            label: format!("Trust parent folder ({})", parent.display()),
            trusted: true,
            updates: vec![
                ProjectTrustUpdate {
                    path: parent.clone(),
                    decision: Some(true),
                },
                ProjectTrustUpdate {
                    path: trust_path.clone(),
                    decision: None,
                },
            ],
            saved_path: Some(parent),
        });
    }
    if include_session_only {
        options.push(ProjectTrustOption {
            label: "Trust (this session only)".to_owned(),
            trusted: true,
            updates: Vec::new(),
            saved_path: None,
        });
    }
    options.push(ProjectTrustOption {
        label: "Do not trust".to_owned(),
        trusted: false,
        updates: vec![ProjectTrustUpdate {
            path: trust_path.clone(),
            decision: Some(false),
        }],
        saved_path: Some(trust_path),
    });
    if include_session_only {
        options.push(ProjectTrustOption {
            label: "Do not trust (this session only)".to_owned(),
            trusted: false,
            updates: Vec::new(),
            saved_path: None,
        });
    }
    options
}

fn read_trust_file(path: &Path) -> Result<TrustFile, TrustStoreError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(TrustFile::new()),
        Err(error) => return Err(error.into()),
    };
    let text = String::from_utf8_lossy(&bytes);
    let parsed: Value = serde_json::from_str(strip_bom(&text)).map_err(|error| {
        TrustStoreError::Invalid(format!(
            "Failed to read trust store {}: {error}",
            path.display()
        ))
    })?;
    let Value::Object(object) = parsed else {
        return Err(TrustStoreError::Invalid(format!(
            "Invalid trust store {}: expected an object",
            path.display()
        )));
    };
    for (key, value) in &object {
        if !matches!(value, Value::Bool(_) | Value::Null) {
            return Err(TrustStoreError::Invalid(format!(
                "Invalid trust store {}: value for {} must be true, false, or null",
                path.display(),
                Value::String(key.clone())
            )));
        }
    }
    Ok(object)
}

fn write_trust_file(path: &Path, data: &TrustFile) -> Result<(), TrustStoreError> {
    let mut keys: Vec<_> = data.keys().collect();
    keys.sort();
    let mut sorted = Map::new();
    for key in keys {
        sorted.insert(key.clone(), data[key].clone());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(sorted))
        .map_err(|error| TrustStoreError::Invalid(error.to_string()))?;
    text.push('\n');
    fs::write(path, text)?;
    Ok(())
}

fn with_trust_file_lock<T>(
    path: &Path,
    run: impl FnOnce() -> Result<T, TrustStoreError>,
) -> Result<T, TrustStoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = acquire_settings_sync(path).map_err(io::Error::other)?;
    let result = run();
    lock.release()?;
    result
}

pub fn has_trust_requiring_project_resources(environment: &SessionEnvironment, cwd: &Path) -> bool {
    has_trust_requiring_project_resources_on(environment, cwd, cfg!(windows))
}

pub fn has_trust_requiring_project_resources_on(
    environment: &SessionEnvironment,
    cwd: &Path,
    windows: bool,
) -> bool {
    let home = environment
        .env("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| environment.home_dir().to_owned());
    let home = canonicalize_path(&resolve_path(
        environment,
        &home.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    ));
    let user_agents_skills = home.join(".agents").join("skills");
    let mut current = canonicalize_path(&resolve_in(environment, cwd));
    let config_dir = current.join(environment.app_config().config_dir_name());
    if TRUST_REQUIRING_PROJECT_CONFIG_RESOURCES
        .iter()
        .any(|entry| config_dir.join(entry).exists())
    {
        return true;
    }
    loop {
        let agents_skills = current.join(".agents").join("skills");
        if !paths_equal_for_platform(&agents_skills, &user_agents_skills, environment, windows)
            && agents_skills.exists()
        {
            return true;
        }
        match current.parent() {
            Some(parent) => current = parent.to_owned(),
            None => return false,
        }
    }
}

pub struct ProjectTrustStore {
    environment: SessionEnvironment,
    trust_path: PathBuf,
    windows: bool,
}

impl ProjectTrustStore {
    pub fn new(environment: &SessionEnvironment, agent_dir: &Path) -> Self {
        Self::new_on(environment, agent_dir, cfg!(windows))
    }

    pub fn new_on(environment: &SessionEnvironment, agent_dir: &Path, windows: bool) -> Self {
        Self {
            environment: environment.clone(),
            trust_path: resolve_in(environment, agent_dir).join("trust.json"),
            windows,
        }
    }

    pub fn get(&self, cwd: &Path) -> Result<ProjectTrustDecision, TrustStoreError> {
        Ok(self.get_entry(cwd)?.map(|entry| entry.decision))
    }

    pub fn get_entry(&self, cwd: &Path) -> Result<Option<ProjectTrustStoreEntry>, TrustStoreError> {
        with_trust_file_lock(&self.trust_path, || {
            let data = read_trust_file(&self.trust_path)?;
            let cwd = normalize_trust_cwd(&self.environment, cwd, self.windows);
            Ok(find_nearest_trust_entry(
                &self.environment,
                &data,
                cwd,
                self.windows,
            ))
        })
    }

    pub fn set(&self, cwd: &Path, decision: ProjectTrustDecision) -> Result<(), TrustStoreError> {
        self.set_many(&[ProjectTrustUpdate {
            path: cwd.to_owned(),
            decision,
        }])
    }

    pub fn set_many(&self, decisions: &[ProjectTrustUpdate]) -> Result<(), TrustStoreError> {
        with_trust_file_lock(&self.trust_path, || {
            let mut data = read_trust_file(&self.trust_path)?;
            for update in decisions {
                let key = normalize_trust_cwd(&self.environment, &update.path, self.windows);
                update_trust_entry(
                    &self.environment,
                    &mut data,
                    &key,
                    update.decision,
                    self.windows,
                );
            }
            write_trust_file(&self.trust_path, &data)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_unc_aliases_keep_saved_denials_and_collapse_on_update() {
        let environment = SessionEnvironment::new(".", ".", |_| None);
        let plain = r"\\server\share\project";
        let verbatim = r"\\?\UNC\server\share\project";
        let decide = |file: &TrustFile, cwd| {
            find_nearest_trust_entry(&environment, file, PathBuf::from(cwd), true)
                .map(|entry| entry.decision)
        };

        let mut file = TrustFile::from_iter([(verbatim.to_owned(), Value::Bool(false))]);
        assert_eq!(decide(&file, plain), Some(false));
        for (plain_decision, verbatim_decision) in [(true, false), (false, true)] {
            file.insert(plain.to_owned(), Value::Bool(plain_decision));
            file.insert(verbatim.to_owned(), Value::Bool(verbatim_decision));
            assert_eq!(decide(&file, plain), Some(false));
            assert_eq!(decide(&file, verbatim), Some(false));
        }

        update_trust_entry(
            &environment,
            &mut file,
            Path::new(verbatim),
            Some(true),
            true,
        );
        assert_eq!(
            file,
            TrustFile::from_iter([(plain.to_owned(), Value::Bool(true))])
        );
        assert_eq!(decide(&file, verbatim), Some(true));
    }
}
