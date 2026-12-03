use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use pixy_core::core::session_environment::SessionEnvironment;

#[expect(clippy::disallowed_methods)]
pub fn host_env_vars() -> Vec<(String, String)> {
    std::env::vars().collect()
}

fn key(name: &str) -> String {
    if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    }
}

pub fn override_vars(
    mut vars: Vec<(String, String)>,
    overrides: &[(&str, &str)],
) -> Vec<(String, String)> {
    vars.retain(|(name, _)| {
        !overrides
            .iter()
            .any(|(replaced, _)| key(replaced) == key(name))
    });
    vars.extend(
        overrides
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    vars
}

pub fn environment_from(
    cwd: impl Into<PathBuf>,
    home: impl Into<PathBuf>,
    vars: Vec<(String, String)>,
) -> SessionEnvironment {
    let lookup: HashMap<String, String> = vars
        .iter()
        .map(|(name, value)| (key(name), value.clone()))
        .collect();
    SessionEnvironment::new(cwd, home, move |name| lookup.get(&key(name)).cloned())
        .with_env_snapshot(vars)
}

pub fn host_session_environment(
    cwd: impl Into<PathBuf>,
    home: impl Into<PathBuf>,
) -> SessionEnvironment {
    environment_from(cwd, home, host_env_vars())
}

pub fn pwd_text(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !cfg!(windows) {
        return text.into_owned();
    }
    let plain = text.trim_start_matches(r"\\?\").replace('\\', "/");
    match plain.split_once(':') {
        Some((drive, rest)) if drive.len() == 1 => {
            format!("/{}{rest}", drive.to_ascii_lowercase())
        }
        _ => plain,
    }
}
