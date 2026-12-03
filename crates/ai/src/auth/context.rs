use std::path::{Path, PathBuf};

use crate::types::ProviderEnv;

use super::types::AuthContext;

pub struct EnvContext<F> {
    env: F,
    home_dir: Option<PathBuf>,
    working_dir: Option<PathBuf>,
}

impl<F> EnvContext<F> {
    pub fn new(env: F, home_dir: Option<PathBuf>) -> Self {
        Self {
            env,
            home_dir,
            working_dir: None,
        }
    }

    pub fn with_working_dir(mut self, working_dir: PathBuf) -> Self {
        self.working_dir = Some(working_dir);
        self
    }
}

impl<F: Fn(&str) -> Option<String> + Send + Sync> AuthContext for EnvContext<F> {
    fn env(&self, name: &str) -> Option<String> {
        self.raw_env(name).filter(|value| !value.trim().is_empty())
    }

    fn raw_env(&self, name: &str) -> Option<String> {
        (self.env)(name)
    }

    fn file_exists(&self, path: &str) -> bool {
        match path.strip_prefix('~') {
            Some(relative) => self.home_dir.as_ref().is_some_and(|home| {
                let path = if relative.starts_with(std::path::is_separator) {
                    home.join(relative.trim_start_matches(std::path::is_separator))
                } else {
                    let mut path = home.clone().into_os_string();
                    path.push(relative);
                    PathBuf::from(path)
                };
                path.exists()
            }),
            None => {
                let path = Path::new(path);
                if path.is_absolute() {
                    path.exists()
                } else {
                    self.working_dir
                        .as_ref()
                        .is_some_and(|cwd| cwd.join(path).exists())
                }
            }
        }
    }
}

pub struct EmptyAuthContext;
impl AuthContext for EmptyAuthContext {}

pub(crate) struct OverlayAuthContext<'a> {
    pub base: &'a dyn AuthContext,
    pub env: Option<&'a ProviderEnv>,
}

impl AuthContext for OverlayAuthContext<'_> {
    fn env(&self, name: &str) -> Option<String> {
        self.env
            .and_then(|env| env.get(name))
            .filter(|value| !value.is_empty())
            .cloned()
            .or_else(|| self.base.env(name))
    }

    fn file_exists(&self, path: &str) -> bool {
        self.base.file_exists(path)
    }
}
